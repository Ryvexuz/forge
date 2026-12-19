use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{
    AssetDb, AssetDbError, AssetKind, ProvenanceRecord, StoreAuditReport,
    gc_store_unreferenced_blobs, sha256_hex, verify_store_dir,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "asset_db_store_audit_{prefix}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn meta(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Three assets (two sharing one payload, so one deduplicated blob) with edges and metadata.
fn sample_db() -> AssetDb {
    let mut db = AssetDb::new();
    let tex = db.upsert(
        "tex/albedo.png",
        AssetKind::Texture,
        b"albedo-pixels".to_vec(),
        meta(&[("format", "png")]),
    );
    let tex_copy = db.upsert(
        "tex/albedo_copy.png",
        AssetKind::Texture,
        b"albedo-pixels".to_vec(),
        BTreeMap::new(),
    );
    let mat = db.upsert(
        "mat/hero.mat",
        AssetKind::Material,
        b"roughness=0.4".to_vec(),
        BTreeMap::new(),
    );
    db.add_dependency(mat, tex).unwrap();
    db.add_dependency(mat, tex_copy).unwrap();
    db
}

fn sorted_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn sorted_referenced_digests() -> Vec<String> {
    let mut v = vec![sha256_hex(b"albedo-pixels"), sha256_hex(b"roughness=0.4")];
    v.sort();
    v
}

fn manifest_body_sha(dir: &Path) -> String {
    let text = fs::read_to_string(dir.join("manifest.txt")).unwrap();
    let trimmed = text.strip_suffix('\n').unwrap();
    let split = trimmed.rfind('\n').unwrap() + 1;
    sha256_hex(&text.as_bytes()[..split])
}

fn assert_only_issue_mentions(report: &StoreAuditReport, needle: &str) {
    assert!(
        !report.issues.is_empty() && report.issues.iter().all(|i| i.contains(needle)),
        "expected every issue to mention '{needle}', got {:?}",
        report.issues
    );
}

#[test]
fn clean_store_passes_audit_with_exact_counts() {
    let dir = TempDir::new("clean");
    let db = sample_db();
    db.save_to_dir(dir.path()).unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(
        report.is_clean(),
        "clean store flagged: {:?}",
        report.issues
    );
    assert_eq!(report.schema, "bsdb-v1");
    assert!(report.manifest_valid);
    assert_eq!(report.asset_count, 3);
    assert_eq!(
        report.referenced_blobs, 2,
        "identical payloads share one blob"
    );
    assert_eq!(report.manifest_sha256, manifest_body_sha(dir.path()));
    assert!(report.issues.is_empty());

    // The audit is read-only: no lock file, no guard, no new entries.
    assert_eq!(
        sorted_names(dir.path()),
        vec!["blobs", "manifest.txt", "store.lock.guard"]
    );
    assert_eq!(
        sorted_names(&dir.path().join("blobs")),
        sorted_referenced_digests()
    );

    // An empty database is also a clean store.
    let empty_dir = TempDir::new("clean_empty");
    AssetDb::new().save_to_dir(empty_dir.path()).unwrap();
    let empty = verify_store_dir(empty_dir.path()).unwrap();
    assert!(empty.is_clean(), "{:?}", empty.issues);
    assert_eq!((empty.asset_count, empty.referenced_blobs), (0, 0));
}

#[test]
fn tampered_manifest_trailer_is_reported_invalid() {
    let dir = TempDir::new("trailer");
    sample_db().save_to_dir(dir.path()).unwrap();
    let manifest = dir.path().join("manifest.txt");
    let text = fs::read_to_string(&manifest).unwrap();
    let body_sha = manifest_body_sha(dir.path());

    // Flip one hex digit of the checksum trailer.
    let trailer_pos = text.rfind("manifest_sha256=").unwrap() + "manifest_sha256=".len();
    let mut bytes = text.clone().into_bytes();
    bytes[trailer_pos] = if bytes[trailer_pos] == b'0' {
        b'1'
    } else {
        b'0'
    };
    fs::write(&manifest, &bytes).unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.is_clean());
    assert!(!report.manifest_valid);
    assert_eq!(report.manifest_sha256, body_sha, "body digest is unchanged");
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.contains("manifest checksum mismatch")),
        "{:?}",
        report.issues
    );
    // Blob findings are withheld rather than computed from an untrusted manifest.
    assert!(report.missing_blobs.is_empty() && report.corrupt_blobs.is_empty());
    assert!(report.orphan_blobs.is_empty());
    assert_eq!(report.asset_count, 0);
    assert!(AssetDb::load_from_dir(dir.path()).is_err());

    // A body edit with the original trailer is caught the same way.
    let edited = text.replacen("version=1", "version=7", 1);
    assert_ne!(edited, text);
    fs::write(&manifest, edited).unwrap();
    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.manifest_valid);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.contains("manifest checksum mismatch"))
    );
    assert_ne!(report.manifest_sha256, body_sha);

    // A removed trailer line is reported as missing.
    let split = text.strip_suffix('\n').unwrap().rfind('\n').unwrap() + 1;
    fs::write(&manifest, &text[..split]).unwrap();
    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.manifest_valid);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.contains("missing manifest_sha256 trailer")),
        "{:?}",
        report.issues
    );
}

#[test]
fn wrong_schema_with_valid_checksum_is_rejected() {
    let dir = TempDir::new("schema");
    sample_db().save_to_dir(dir.path()).unwrap();
    let manifest = dir.path().join("manifest.txt");
    let text = fs::read_to_string(&manifest).unwrap();
    let split = text.strip_suffix('\n').unwrap().rfind('\n').unwrap() + 1;
    let body = text[..split].replacen("schema=bsdb-v1", "schema=bsdb-v9", 1);
    fs::write(
        &manifest,
        format!("{body}manifest_sha256={}\n", sha256_hex(body.as_bytes())),
    )
    .unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.manifest_valid);
    assert_eq!(report.schema, "bsdb-v9");
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.contains("unsupported store schema"))
    );
}

#[test]
fn missing_blob_is_reported() {
    let dir = TempDir::new("missing");
    sample_db().save_to_dir(dir.path()).unwrap();
    let missing = sha256_hex(b"roughness=0.4");
    fs::remove_file(dir.path().join("blobs").join(&missing)).unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.is_clean());
    assert!(report.manifest_valid, "the manifest itself is intact");
    assert_eq!(report.missing_blobs, vec![missing.clone()]);
    assert!(report.corrupt_blobs.is_empty());
    assert!(report.orphan_blobs.is_empty());
    assert_eq!(report.issues, vec![format!("missing blob blobs/{missing}")]);
    assert!(AssetDb::load_from_dir(dir.path()).is_err());
}

#[test]
fn bit_flipped_blob_is_reported_corrupt() {
    let dir = TempDir::new("bitflip");
    sample_db().save_to_dir(dir.path()).unwrap();
    let target = sha256_hex(b"albedo-pixels");
    let path = dir.path().join("blobs").join(&target);
    let mut bytes = fs::read(&path).unwrap();
    bytes[3] ^= 0x01;
    fs::write(&path, &bytes).unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.is_clean());
    assert!(report.manifest_valid);
    assert_eq!(report.corrupt_blobs, vec![target.clone()]);
    assert!(report.missing_blobs.is_empty());
    assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
    let issue = &report.issues[0];
    assert!(
        issue.starts_with(&format!("corrupt blob blobs/{target}")),
        "{issue}"
    );
    assert!(
        issue.contains(&sha256_hex(&bytes)),
        "reports actual digest: {issue}"
    );
    assert!(
        issue.contains("fnv64"),
        "same length, so sha256 and fnv64 differ: {issue}"
    );
    assert!(!issue.contains("length"), "length is unchanged: {issue}");

    // Truncation is also reported with the length mismatch.
    fs::write(&path, &bytes[..5]).unwrap();
    let report = verify_store_dir(dir.path()).unwrap();
    assert_eq!(report.corrupt_blobs, vec![target]);
    assert!(
        report.issues[0].contains("length 5 (expected 13)"),
        "{:?}",
        report.issues
    );
}

#[test]
fn orphans_and_temp_files_are_reported_then_collected() {
    let dir = TempDir::new("gc");
    let db = sample_db();
    db.save_to_dir(dir.path()).unwrap();
    let blobs = dir.path().join("blobs");
    let manifest_before = fs::read(dir.path().join("manifest.txt")).unwrap();

    let orphan_payload = b"stale-asset-revision".to_vec();
    let orphan = sha256_hex(&orphan_payload);
    fs::write(blobs.join(&orphan), &orphan_payload).unwrap();
    let blob_tmp = format!(".tmp.{orphan}.999.7");
    fs::write(blobs.join(&blob_tmp), b"partial").unwrap();
    let root_tmp = ".tmp.manifest.txt.999.8".to_string();
    fs::write(dir.path().join(&root_tmp), b"half-written manifest").unwrap();

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(!report.is_clean());
    assert!(report.manifest_valid);
    assert!(report.missing_blobs.is_empty() && report.corrupt_blobs.is_empty());
    assert_eq!(report.orphan_blobs, vec![orphan.clone()]);
    let mut expected_temps = vec![root_tmp.clone(), format!("blobs/{blob_tmp}")];
    expected_temps.sort();
    assert_eq!(report.stale_temp_files, expected_temps);
    assert!(
        report
            .stale_temp_files
            .iter()
            .all(|p| !p.contains("store.lock")),
        "the permanent lock guard is never a stale file"
    );
    assert_eq!(report.issues.len(), 3, "{:?}", report.issues);

    let gc = gc_store_unreferenced_blobs(dir.path()).unwrap();
    assert_eq!(gc.removed_blobs, vec![orphan.clone()]);
    assert_eq!(gc.removed_temp_files, vec![format!("blobs/{blob_tmp}")]);
    assert_eq!(
        gc.bytes_reclaimed,
        (orphan_payload.len() + b"partial".len()) as u64
    );

    // Referenced blobs, manifest and lock guard survive; root temp is reported, not removed.
    assert_eq!(sorted_names(&blobs), sorted_referenced_digests());
    assert_eq!(
        fs::read(dir.path().join("manifest.txt")).unwrap(),
        manifest_before
    );
    let mut root = vec![
        root_tmp.clone(),
        "blobs".to_string(),
        "manifest.txt".to_string(),
        "store.lock.guard".to_string(),
    ];
    root.sort();
    assert_eq!(sorted_names(dir.path()), root);

    let after = verify_store_dir(dir.path()).unwrap();
    assert!(after.orphan_blobs.is_empty());
    assert_eq!(after.stale_temp_files, vec![root_tmp.clone()]);
    fs::remove_file(dir.path().join(&root_tmp)).unwrap();
    assert!(verify_store_dir(dir.path()).unwrap().is_clean());

    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    assert!(loaded.diff_against(&db).is_empty());
    assert_eq!(
        loaded
            .get_by_uri("tex/albedo.png")
            .unwrap()
            .payload
            .as_slice(),
        b"albedo-pixels"
    );

    // A second pass has nothing left to collect.
    let again = gc_store_unreferenced_blobs(dir.path()).unwrap();
    assert!(again.removed_blobs.is_empty() && again.removed_temp_files.is_empty());
    assert_eq!(again.bytes_reclaimed, 0);
}

#[test]
fn gc_refuses_corrupted_manifest_without_deleting() {
    let dir = TempDir::new("gc_refuse");
    sample_db().save_to_dir(dir.path()).unwrap();
    let blobs = dir.path().join("blobs");
    let orphan = sha256_hex(b"orphan");
    fs::write(blobs.join(&orphan), b"orphan").unwrap();
    fs::write(blobs.join(".tmp.x.1.1"), b"tmp").unwrap();

    let manifest = dir.path().join("manifest.txt");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replacen("len=13", "len=14", 1)).unwrap();

    let blobs_before = sorted_names(&blobs);
    let err = gc_store_unreferenced_blobs(dir.path()).unwrap_err();
    match &err {
        AssetDbError::CorruptStore(msg) => {
            assert!(msg.contains("refusing to garbage-collect"), "{msg}");
            assert!(msg.contains("manifest checksum mismatch"), "{msg}");
        }
        other => panic!("expected CorruptStore, got {other:?}"),
    }
    assert_eq!(sorted_names(&blobs), blobs_before, "zero deletions");
    assert!(blobs_before.contains(&orphan));
    assert!(dir.path().join("store.lock.guard").is_file());
    assert!(
        !dir.path().join("store.lock").exists(),
        "lock released after refusal"
    );
}

#[test]
fn gc_refuses_when_referenced_blob_is_missing_or_corrupt() {
    let dir = TempDir::new("gc_refuse_blob");
    sample_db().save_to_dir(dir.path()).unwrap();
    let blobs = dir.path().join("blobs");
    let orphan = sha256_hex(b"orphan");
    fs::write(blobs.join(&orphan), b"orphan").unwrap();

    let referenced = sha256_hex(b"roughness=0.4");
    fs::write(blobs.join(&referenced), b"roughness=0.5").unwrap();
    let err = gc_store_unreferenced_blobs(dir.path()).unwrap_err();
    assert!(
        matches!(&err, AssetDbError::CorruptStore(m) if m.contains("corrupt blob")),
        "{err:?}"
    );
    assert!(blobs.join(&orphan).is_file());

    fs::remove_file(blobs.join(&referenced)).unwrap();
    let err = gc_store_unreferenced_blobs(dir.path()).unwrap_err();
    assert!(
        matches!(&err, AssetDbError::CorruptStore(m) if m.contains("missing blob")),
        "{err:?}"
    );
    assert!(blobs.join(&orphan).is_file());
}

#[cfg(unix)]
#[test]
fn symlinked_store_paths_are_rejected() {
    use std::os::unix::fs::symlink;

    let real = TempDir::new("symlink_real");
    sample_db().save_to_dir(real.path()).unwrap();
    let links = TempDir::new("symlink_links");

    let store_link = links.path().join("store");
    symlink(real.path(), &store_link).unwrap();
    assert!(matches!(
        verify_store_dir(&store_link),
        Err(AssetDbError::CorruptStore(m)) if m.contains("symlink")
    ));
    assert!(gc_store_unreferenced_blobs(&store_link).is_err());

    let manifest_store = TempDir::new("symlink_manifest");
    fs::create_dir_all(manifest_store.path().join("blobs")).unwrap();
    symlink(
        real.path().join("manifest.txt"),
        manifest_store.path().join("manifest.txt"),
    )
    .unwrap();
    assert!(matches!(
        verify_store_dir(manifest_store.path()),
        Err(AssetDbError::CorruptStore(m)) if m.contains("symlink")
    ));

    let blobs_store = TempDir::new("symlink_blobs");
    fs::copy(
        real.path().join("manifest.txt"),
        blobs_store.path().join("manifest.txt"),
    )
    .unwrap();
    symlink(real.path().join("blobs"), blobs_store.path().join("blobs")).unwrap();
    assert!(matches!(
        verify_store_dir(blobs_store.path()),
        Err(AssetDbError::CorruptStore(m)) if m.contains("symlink")
    ));
}

#[test]
fn missing_store_is_an_error_not_a_report() {
    let dir = TempDir::new("absent");
    let absent = dir.path().join("nope");
    assert!(matches!(
        verify_store_dir(&absent),
        Err(AssetDbError::Io { .. })
    ));
    let no_manifest = TempDir::new("no_manifest");
    assert!(matches!(
        verify_store_dir(no_manifest.path()),
        Err(AssetDbError::Io { path, .. }) if path.ends_with("manifest.txt")
    ));
}

#[test]
fn diff_detects_added_removed_modified_and_edge_changes() {
    let mut base = AssetDb::new();
    let tex = base.upsert(
        "tex/a.png",
        AssetKind::Texture,
        vec![1, 2, 3],
        BTreeMap::new(),
    );
    let mesh = base.upsert("mesh/b.obj", AssetKind::Mesh, vec![4, 5], BTreeMap::new());
    let mat = base.upsert("mat/c.mat", AssetKind::Material, vec![6], BTreeMap::new());
    let gone = base.upsert("audio/d.wav", AssetKind::Audio, vec![7], BTreeMap::new());
    let script = base.upsert("script/e.lua", AssetKind::Script, vec![8], BTreeMap::new());
    base.add_dependency(mat, tex).unwrap();
    base.add_dependency(mesh, mat).unwrap();
    base.add_dependency(gone, tex).unwrap();

    assert!(base.diff_against(&base).is_empty());
    assert!(base.diff_against(&base.clone()).is_empty());

    let mut next = base.clone();
    // Modified: new payload (hash/size/version), metadata-only change.
    next.upsert(
        "tex/a.png",
        AssetKind::Texture,
        vec![1, 2, 3, 4],
        BTreeMap::new(),
    );
    next.upsert(
        "script/e.lua",
        AssetKind::Script,
        vec![8],
        meta(&[("entry", "main")]),
    );
    // Removed (its edge goes with it), plus one new asset.
    next.remove_by_uri("audio/d.wav").unwrap();
    let added = next.upsert("scene/f.scene", AssetKind::Scene, vec![9], BTreeMap::new());
    // Edge changes on surviving assets.
    assert!(next.remove_dependency(mesh, mat));
    next.add_dependency(added, mesh).unwrap();
    next.add_dependency(mesh, script).unwrap();
    // Unchanged: `mesh/b.obj` and `mat/c.mat` records.

    let diff = next.diff_against(&base);
    assert_eq!(diff.added, vec!["scene/f.scene"]);
    assert_eq!(diff.removed, vec!["audio/d.wav"]);
    assert_eq!(diff.modified, vec!["script/e.lua", "tex/a.png"]);
    assert_eq!(
        diff.dependency_changes,
        vec![
            "added mesh/b.obj -> script/e.lua",
            "added scene/f.scene -> mesh/b.obj",
            "removed audio/d.wav -> tex/a.png",
            "removed mesh/b.obj -> mat/c.mat",
        ]
    );
    assert!(!diff.is_empty());

    // The reverse diff swaps added/removed and edge directions.
    let rev = base.diff_against(&next);
    assert_eq!(rev.added, diff.removed);
    assert_eq!(rev.removed, diff.added);
    assert_eq!(rev.modified, diff.modified);
    let mut flipped: Vec<String> = diff
        .dependency_changes
        .iter()
        .map(|c| match c.strip_prefix("added ") {
            Some(rest) => format!("removed {rest}"),
            None => format!("added {}", c.strip_prefix("removed ").unwrap()),
        })
        .collect();
    flipped.sort();
    assert_eq!(rev.dependency_changes, flipped);

    // Deterministic across repeated calls and across a save/load round trip.
    assert_eq!(next.diff_against(&base), diff);
    let dir = TempDir::new("diff_roundtrip");
    next.save_to_dir(dir.path()).unwrap();
    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    assert!(loaded.diff_against(&next).is_empty());
    assert_eq!(loaded.diff_against(&base), diff);
    let _ = (tex, gone);
}

#[test]
fn diff_flags_kind_change_and_same_size_payload_change() {
    let mut base = AssetDb::new();
    base.upsert("a", AssetKind::Generic, vec![1, 2], BTreeMap::new());
    base.upsert("b", AssetKind::Generic, vec![3, 4], BTreeMap::new());
    let mut next = base.clone();
    next.upsert("a", AssetKind::Mesh, vec![1, 2], BTreeMap::new());
    next.upsert("b", AssetKind::Generic, vec![4, 3], BTreeMap::new());
    let diff = next.diff_against(&base);
    assert_eq!(diff.modified, vec!["a", "b"]);
    assert!(diff.added.is_empty() && diff.removed.is_empty());
    assert!(diff.dependency_changes.is_empty());
}

#[test]
fn issues_only_describe_real_findings() {
    let dir = TempDir::new("issue_scope");
    sample_db().save_to_dir(dir.path()).unwrap();
    fs::write(dir.path().join("blobs").join(".tmp.only.1.1"), b"x").unwrap();
    let report = verify_store_dir(dir.path()).unwrap();
    assert!(report.manifest_valid);
    assert_eq!(report.stale_temp_files, vec!["blobs/.tmp.only.1.1"]);
    assert_only_issue_mentions(&report, "stale temporary file blobs/.tmp.only.1.1");
}

/// `sample_db` plus provenance on `mat/hero.mat` with a parent digest and two params.
fn provenance_db() -> AssetDb {
    let mut db = sample_db();
    let mat = db.get_by_uri("mat/hero.mat").unwrap().id;
    let prov = ProvenanceRecord::new(
        "baker tool",
        "1.2",
        "bake/normal",
        vec![sha256_hex(b"albedo-pixels"), sha256_hex(b"roughness=0.4")],
        meta(&[("lod", "2"), ("quality", "high")]),
    );
    db.set_provenance(mat, prov).unwrap();
    db
}

/// Rewrite the manifest body with `edit` and store a matching checksum trailer, so
/// only the structural checks can reject it.
fn rewrite_body_with_valid_checksum(dir: &Path, edit: impl FnOnce(&str) -> String) {
    let manifest = dir.join("manifest.txt");
    let text = fs::read_to_string(&manifest).unwrap();
    let split = text.strip_suffix('\n').unwrap().rfind('\n').unwrap() + 1;
    let body = edit(&text[..split]);
    assert_ne!(body, text[..split], "edit must change the manifest body");
    fs::write(
        &manifest,
        format!("{body}manifest_sha256={}\n", sha256_hex(body.as_bytes())),
    )
    .unwrap();
}

/// Apply `edit` to every manifest line starting with `prefix`.
fn edit_lines(body: &str, prefix: &str, edit: impl Fn(&str) -> String) -> String {
    body.split_inclusive('\n')
        .map(|line| {
            if line.starts_with(prefix) {
                let bare = line.strip_suffix('\n').unwrap();
                format!("{}\n", edit(bare))
            } else {
                line.to_string()
            }
        })
        .collect()
}

/// Replace (or with `None`, drop) the `key=` token of one manifest line.
fn set_token(line: &str, key: &str, value: Option<&str>) -> String {
    let prefix = format!("{key}=");
    let mut found = false;
    let tokens: Vec<String> = line
        .split(' ')
        .filter_map(|tok| {
            if tok.starts_with(&prefix) {
                found = true;
                value.map(|v| format!("{key}={v}"))
            } else {
                Some(tok.to_string())
            }
        })
        .collect();
    assert!(found, "line '{line}' has no '{key}' token");
    tokens.join(" ")
}

/// The audit and the loader must both reject the store, and the audit must say why.
fn assert_rejected_by_audit_and_loader(dir: &Path, needle: &str) {
    let report = verify_store_dir(dir).unwrap();
    assert!(!report.manifest_valid, "audit accepted: {needle}");
    assert!(!report.is_clean());
    assert!(
        report.issues.iter().any(|i| i.contains(needle)),
        "expected an issue mentioning '{needle}', got {:?}",
        report.issues
    );
    assert!(
        AssetDb::load_from_dir(dir).is_err(),
        "loader accepted a manifest the audit rejects ({needle})"
    );
}

fn fresh_store(prefix: &str, db: &AssetDb) -> TempDir {
    let dir = TempDir::new(prefix);
    db.save_to_dir(dir.path()).unwrap();
    dir
}

#[test]
fn valid_provenance_and_params_pass_audit_and_load() {
    let db = provenance_db();
    let dir = fresh_store("prov_ok", &db);
    let text = fs::read_to_string(dir.path().join("manifest.txt")).unwrap();
    assert_eq!(text.matches("\nprov ").count(), 1);
    assert_eq!(text.matches("\nprov_param ").count(), 2);

    let report = verify_store_dir(dir.path()).unwrap();
    assert!(report.is_clean(), "{:?}", report.issues);
    assert_eq!(report.asset_count, 3);
    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    let mat = loaded.get_by_uri("mat/hero.mat").unwrap().id;
    let prov = loaded.provenance(mat).unwrap();
    assert_eq!(prov.parent_hashes.len(), 2);
    assert_eq!(prov.params.len(), 2);
}

#[test]
fn checksummed_but_corrupt_meta_lines_are_rejected() {
    let db = sample_db();

    let dir = fresh_store("meta_no_val", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "meta ", |l| set_token(l, "val", None))
    });
    assert_rejected_by_audit_and_loader(dir.path(), "val");

    let dir = fresh_store("meta_no_key", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "meta ", |l| set_token(l, "key", None))
    });
    assert_rejected_by_audit_and_loader(dir.path(), "key");

    let dir = fresh_store("meta_dup", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "meta ", |l| {
            format!("{l}\n{}", set_token(l, "val", Some("jpg")))
        })
    });
    assert_rejected_by_audit_and_loader(dir.path(), "duplicate metadata key 'format'");
}

#[test]
fn checksummed_but_corrupt_prov_lines_are_rejected() {
    let db = provenance_db();
    let bad_parent = format!("{},zz", sha256_hex(b"albedo-pixels"));
    let cases: [(&str, &str, Option<&str>, &str); 6] = [
        ("prov_no_tool", "tool", None, "tool"),
        ("prov_no_ver", "ver", None, "ver"),
        ("prov_no_transform", "transform", None, "transform"),
        ("prov_bad_ts", "ts", Some("12x"), "invalid timestamp"),
        ("prov_no_parents", "parents", None, "parents"),
        (
            "prov_bad_parent",
            "parents",
            Some(bad_parent.as_str()),
            "provenance parent",
        ),
    ];
    for (prefix, key, value, needle) in cases {
        let dir = fresh_store(prefix, &db);
        rewrite_body_with_valid_checksum(dir.path(), |b| {
            edit_lines(b, "prov ", |l| set_token(l, key, value))
        });
        assert_rejected_by_audit_and_loader(dir.path(), needle);
    }

    // A timestamp beyond u64 still fits the loader's u128 and stays valid.
    let dir = fresh_store("prov_big_ts", &db);
    let big = (u128::from(u64::MAX) + 1).to_string();
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "prov ", |l| set_token(l, "ts", Some(&big)))
    });
    assert!(verify_store_dir(dir.path()).unwrap().is_clean());
    AssetDb::load_from_dir(dir.path()).unwrap();
}

#[test]
fn checksummed_but_corrupt_prov_param_lines_are_rejected() {
    let db = provenance_db();

    let dir = fresh_store("param_no_val", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "prov_param ", |l| set_token(l, "val", None))
    });
    assert_rejected_by_audit_and_loader(dir.path(), "val");

    let dir = fresh_store("param_no_key", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "prov_param ", |l| set_token(l, "key", None))
    });
    assert_rejected_by_audit_and_loader(dir.path(), "key");

    let dir = fresh_store("param_dup", &db);
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        edit_lines(b, "prov_param ", |l| set_token(l, "key", Some("lod")))
    });
    assert_rejected_by_audit_and_loader(dir.path(), "duplicate provenance param 'lod'");
}

#[test]
fn checksummed_crlf_manifest_is_rejected() {
    let dir = fresh_store("crlf", &sample_db());
    rewrite_body_with_valid_checksum(dir.path(), |b| b.replace('\n', "\r\n"));
    assert_rejected_by_audit_and_loader(dir.path(), "unsupported store schema");
}

#[test]
fn checksummed_multi_node_dependency_cycle_is_rejected() {
    // sample_db has mat(3) -> tex(1); adding tex(1) -> mat(3) closes a two-node cycle.
    let dir = fresh_store("cycle2", &sample_db());
    rewrite_body_with_valid_checksum(dir.path(), |b| format!("{b}dep from=1 to=3\n"));
    assert_rejected_by_audit_and_loader(dir.path(), "dependency cycle");

    // A three-node cycle 1 -> 2 -> 3 -> 1 through the existing 3 -> 1 edge.
    let dir = fresh_store("cycle3", &sample_db());
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        let without_3_to_2 = b.replace("dep from=3 to=2\n", "");
        format!("{without_3_to_2}dep from=1 to=2\ndep from=2 to=3\n")
    });
    assert_rejected_by_audit_and_loader(dir.path(), "dependency cycle");

    // An edge to an asset that no record declares is rejected after all records parse.
    let dir = fresh_store("dep_unknown", &sample_db());
    rewrite_body_with_valid_checksum(dir.path(), |b| format!("{b}dep from=3 to=99\n"));
    assert_rejected_by_audit_and_loader(dir.path(), "unknown asset 99");
}

#[test]
fn dependency_line_before_its_records_is_valid() {
    let dir = fresh_store("dep_first", &sample_db());
    rewrite_body_with_valid_checksum(dir.path(), |b| {
        let mut deps = String::new();
        let mut rest = String::new();
        for line in b.split_inclusive('\n') {
            if line.starts_with("dep ") {
                deps.push_str(line);
            } else {
                rest.push_str(line);
            }
        }
        assert_eq!(deps.lines().count(), 2);
        // Insert the dep lines right after the schema and next_id headers.
        let header_end = rest.match_indices('\n').nth(1).unwrap().0 + 1;
        format!("{}{deps}{}", &rest[..header_end], &rest[header_end..])
    });

    let loaded = AssetDb::load_from_dir(dir.path()).unwrap();
    assert!(loaded.diff_against(&sample_db()).is_empty());
    let report = verify_store_dir(dir.path()).unwrap();
    assert!(report.is_clean(), "{:?}", report.issues);
    assert_eq!(report.asset_count, 3);
}
