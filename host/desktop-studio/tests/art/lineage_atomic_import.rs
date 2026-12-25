//! Portable imports must adopt the complete artifact set and database together.
use crate::scratch;
use foundation::path::Canonical as _;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use desktop_studio::{
    DesktopStudioApp,
    asset_lineage_bridge::{
        AssetLineageError, BundleExportSpec, export_portable_bundle, verify_and_import_bundle,
    },
    modes_ui::ModeUiAction,
    studio_shell::StudioId,
    win32_host::HostEvent,
};

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    bundle: PathBuf,
    dest: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "lineage-import",
        )
        .canonical()
        .unwrap();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("a.bin"), b"first").unwrap();
        fs::write(source.join("b.bin"), b"second").unwrap();
        Self {
            source,
            bundle: root.join("bundle"),
            dest: root.join("dest"),
            root,
        }
    }

    fn export(&self, db: &AssetDb) {
        let spec = BundleExportSpec {
            extra_artifacts: vec!["a.bin".into(), "b.bin".into()],
            ..Default::default()
        };
        export_portable_bundle(db, &self.source, &self.bundle, &spec).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn put(db: &mut AssetDb, uri: &str, bytes: &[u8]) -> AssetId {
    db.upsert(uri, AssetKind::Generic, bytes.to_vec(), Default::default())
}

#[test]
fn conflicting_second_artifact_cannot_publish_the_first_or_clobber_local_edits() {
    let fx = Fixture::new();
    let mut source = AssetDb::new();
    put(&mut source, "asset://new", b"new");
    fx.export(&source);
    fs::create_dir(&fx.dest).unwrap();
    fs::write(fx.dest.join("b.bin"), b"local!").unwrap();
    fs::write(fx.dest.join("keep"), b"unrelated").unwrap();
    let mut db = AssetDb::new();
    let existing = put(&mut db, "asset://existing", b"keep");
    let events = db.subscribe("observer", None);
    let result = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut db);
    assert!(result.is_err());
    assert!(!fx.dest.join("a.bin").exists());
    assert_eq!(fs::read(fx.dest.join("b.bin")).unwrap(), b"local!");
    assert_eq!(fs::read(fx.dest.join("keep")).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(&fx.dest).unwrap().count(), 2);
    assert_eq!(db.asset_count(), 1);
    assert_eq!(db.get(existing).unwrap().payload.as_slice(), b"keep");
    assert!(db.drain_events(events).is_empty());

    fs::rename(fx.dest.join("b.bin"), fx.dest.join("saved")).unwrap();
    let report = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut db).unwrap();
    assert_eq!(report.imported_artifact_count, 2);
    assert_eq!(report.bytes_copied, 11);
    assert_eq!(db.asset_count(), 2);
    assert_eq!(db.drain_events(events).len(), 1);
    for rel in ["a.bin", "b.bin"] {
        assert_eq!(
            sha256_hex(&fs::read(fx.dest.join(rel)).unwrap()),
            sha256_hex(&fs::read(fx.source.join(rel)).unwrap())
        );
    }
    let retry = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut db).unwrap();
    assert_eq!(retry.id_map, report.id_map);
    assert_eq!(retry.bytes_copied, 0);
    assert!(db.drain_events(events).is_empty());
}

#[test]
fn importing_an_older_hero_cannot_detach_the_live_canvas_from_its_pin() {
    const HERO: &str = "textures://hero/painted_albedo.png";
    let fx = Fixture::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    for u in [0.2, 0.8] {
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u, v: 0.5 })
            .unwrap();
        app.handle_event(HostEvent::ViewportPointerUp).unwrap();
        if !fx.bundle.exists() {
            fx.export(&app.workspace.context.doc.db);
        }
    }
    let dirty = app.dirty_documents();
    let db = &mut app.workspace.context.doc.db;
    let id = db.get_by_uri(HERO).unwrap().id;
    let current = db.source_revision(id).unwrap();
    assert_eq!(current.version, 2);
    let events = db.subscribe("viewer", None);
    assert!(verify_and_import_bundle(&fx.bundle, &fx.dest, db).is_err());
    assert_eq!(db.source_revision(id).unwrap(), current);
    assert_eq!(
        db.get(id).unwrap().payload.as_slice(),
        app.workspace.interactive.paint.pixels.as_flattened()
    );
    assert!(db.drain_events(events).is_empty());
    assert_eq!(app.dirty_documents(), dirty);
    assert!(!fx.dest.exists());
}

#[test]
fn a_destination_nested_in_the_bundle_cannot_overwrite_its_members() {
    let fx = Fixture::new();
    fx.export(&AssetDb::new());
    let nested = fx.bundle.join("unpacked");
    let mut db = AssetDb::new();
    assert!(verify_and_import_bundle(&fx.bundle, &nested, &mut db).is_err());
    assert!(!nested.exists());
}

#[cfg(unix)]
#[test]
fn root_ancestors_must_not_be_links_even_if_the_leaf_is_real_or_missing() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    fx.export(&AssetDb::new());
    let linked = fx.root.join("link");
    symlink(&fx.root, &linked).unwrap();
    let mut db = AssetDb::new();
    for (source, dest) in [
        (linked.join("bundle"), fx.dest.clone()),
        (fx.bundle.clone(), linked.join("dest")),
    ] {
        assert!(matches!(
            verify_and_import_bundle(&source, &dest, &mut db),
            Err(AssetLineageError::SymlinkRejected { .. })
        ));
        assert!(!fx.dest.exists());
    }
}

#[test]
fn a_subset_keeps_the_requested_closure_and_its_large_payload_only() {
    let fx = Fixture::new();
    let mut db = AssetDb::new();
    let private = db.upsert(
        "watched://unrelated",
        AssetKind::Script,
        b"private content".to_vec(),
        BTreeMap::from([
            ("artifact_path".into(), "a.bin".into()),
            ("source_path".into(), "local/checkout/private.rs".into()),
        ]),
    );
    let payload: Vec<_> = (0..2 * 1024 * 1024 + 17).map(|i| (i % 251) as u8).collect();
    let image = put(&mut db, "in://image", &payload);
    let output = db.upsert(
        "out://scene",
        AssetKind::Scene,
        b"scene".to_vec(),
        BTreeMap::from([("artifact_path".into(), "b.bin".into())]),
    );
    db.add_dependency(output, image).unwrap();
    let backup = export_portable_bundle(
        &db,
        &fx.source,
        &fx.root.join("backup"),
        &BundleExportSpec::default(),
    )
    .unwrap();
    assert!(backup.assets.iter().any(|a| a.id == private));
    let subset = export_portable_bundle(
        &db,
        &fx.source,
        &fx.bundle,
        &BundleExportSpec {
            root_asset_ids: Some(vec![output]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(subset.assets.len(), 2);
    assert!(!subset.to_canonical_json().unwrap().contains("private.rs"));
    assert!(
        !fx.bundle
            .join("payloads")
            .join(sha256_hex(b"private content"))
            .exists()
    );
    let mut target = AssetDb::new();
    let report = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut target).unwrap();
    assert_eq!(report.imported_artifacts, ["b.bin"]);
    assert!(target.get_by_uri("watched://unrelated").is_none());
    assert_eq!(
        target.dependencies(report.id_map[&output]),
        vec![report.id_map[&image]]
    );
    assert_eq!(
        target
            .get(report.id_map[&image])
            .unwrap()
            .payload
            .as_slice(),
        payload.as_slice()
    );
    assert!(!fx.dest.join("a.bin").exists());
    assert_eq!(fs::read(fx.dest.join("b.bin")).unwrap(), b"second");
}

#[test]
fn equal_payloads_cannot_rebind_a_resident_uri_to_different_ancestry() {
    let fx = Fixture::new();
    let mut source = AssetDb::new();
    let incoming = put(&mut source, "parent://incoming", b"identical");
    let output = put(&mut source, "out://shared", b"same");
    source.add_dependency(output, incoming).unwrap();
    fx.export(&source);
    let mut target = AssetDb::new();
    let old = put(&mut target, "parent://original", b"identical");
    let existing = put(&mut target, "out://shared", b"same");
    target.add_dependency(existing, old).unwrap();
    let observer = target.subscribe("live", None);
    assert!(verify_and_import_bundle(&fx.bundle, &fx.dest, &mut target).is_err());
    assert_eq!(target.asset_count(), 2);
    assert_eq!(target.dependencies(existing), vec![old]);
    assert_eq!(target.dependents(old), vec![existing]);
    assert!(target.drain_events(observer).is_empty());
    assert!(!fx.dest.exists());
}

#[test]
fn valid_store_from_a_different_bundle_is_not_proof_of_membership() {
    let fx = Fixture::new();
    let mut source = AssetDb::new();
    put(&mut source, "source://a", b"same");
    fx.export(&source);
    let store = fx.bundle.join("store");
    fs::rename(&store, fx.root.join("original-store")).unwrap();
    let mut other = AssetDb::new();
    put(&mut other, "source://b", b"same");
    other.save_to_dir(&store).unwrap();
    assert!(asset_db::verify_store_dir(&store).unwrap().is_clean());
    let mut target = AssetDb::new();
    assert!(matches!(
        verify_and_import_bundle(&fx.bundle, &fx.dest, &mut target),
        Err(AssetLineageError::StoreAuditFailed(_))
    ));
    assert_eq!(target.asset_count(), 0);
    assert!(!fx.dest.exists());
}

#[test]
fn duplicate_uri_in_a_rechecksummed_manifest_is_rejected_before_copy() {
    use foundation::json::{JsonValue, parse_json, to_json_canonical};
    let fx = Fixture::new();
    let mut source = AssetDb::new();
    put(&mut source, "source://a", b"a");
    put(&mut source, "source://b", b"b");
    fx.export(&source);
    let path = fx.bundle.join("bundle_manifest.json");
    let JsonValue::Object(mut manifest) = parse_json(&fs::read_to_string(&path).unwrap()).unwrap()
    else {
        panic!("expected manifest object")
    };
    manifest.remove("manifest_sha256");
    let JsonValue::Array(assets) = manifest.get_mut("assets").unwrap() else {
        panic!("expected asset array")
    };
    let JsonValue::Object(second) = &mut assets[1] else {
        panic!("expected asset object")
    };
    second.insert("uri".into(), JsonValue::String("source://a".into()));
    let body = to_json_canonical(&JsonValue::Object(manifest.clone())).unwrap();
    manifest.insert(
        "manifest_sha256".into(),
        JsonValue::String(sha256_hex(body.as_bytes())),
    );
    fs::write(
        path,
        to_json_canonical(&JsonValue::Object(manifest)).unwrap(),
    )
    .unwrap();
    let mut db = AssetDb::new();
    assert!(matches!(
        verify_and_import_bundle(&fx.bundle,&fx.dest,&mut db),
        Err(AssetLineageError::ManifestCorrupt(reason)) if reason.contains("duplicate asset uri")
    ));
    assert_eq!(db.asset_count(), 0);
    assert!(!fx.dest.exists());
}

#[test]
fn reverse_id_diamond_imports_parents_first_and_reuses_matching_edges() {
    let fx = Fixture::new();
    let mut source = AssetDb::new();
    let output = put(&mut source, "asset://output", b"final");
    let left = put(&mut source, "asset://left", b"left");
    let right = put(&mut source, "asset://right", b"right");
    let input = put(&mut source, "asset://input", b"base");
    for edge in [
        (output, left),
        (output, right),
        (left, input),
        (right, input),
    ] {
        source.add_dependency(edge.0, edge.1).unwrap();
    }
    fx.export(&source);
    let mut destination = AssetDb::new();
    let unrelated = put(&mut destination, "asset://notes", b"keep");
    let existing = put(&mut destination, "asset://input", b"base");
    let report = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut destination).unwrap();
    assert_eq!(report.imported_edge_count, 4);
    assert_eq!(report.imported_asset_count, 4);
    assert_eq!(report.id_map[&input], existing);
    let local = |id| report.id_map[&id];
    assert_eq!(destination.dependencies(local(left)), vec![existing]);
    assert_eq!(destination.dependencies(local(right)), vec![existing]);
    let mut both = vec![local(left), local(right)];
    both.sort_unstable();
    assert_eq!(destination.dependencies(local(output)), both);
    assert_eq!(
        destination.get(unrelated).unwrap().payload.as_slice(),
        b"keep"
    );
    assert_eq!(
        destination.get(local(output)).unwrap().payload.as_slice(),
        b"final"
    );
    let events = destination.subscribe("unchanged", None);
    let retry = verify_and_import_bundle(&fx.bundle, &fx.dest, &mut destination).unwrap();
    assert_eq!(retry.id_map, report.id_map);
    assert_eq!(retry.bytes_copied, 0);
    assert!(destination.drain_events(events).is_empty());
}
