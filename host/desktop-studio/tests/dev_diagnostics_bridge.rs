#[path = "../src/dev_diagnostics_bridge.rs"]
mod dev_diagnostics_bridge;

use asset_db::{AssetDb, AssetKind, ProvenanceRecord};
use code_editor::JsonValue;
use code_editor::digest::sha256_hex;
use dev_diagnostics_bridge::{
    DevDiagnosticsError, DevDiagnosticsSpec, DevSourceFile, HARD_MAX_FILE_BYTES,
    HOTSPOT_CSV_FILENAME, MAX_DIAGNOSTICS_TOTAL, MAX_FILES, SARIF_FILENAME, SARIF_SCHEMA_URI,
    SARIF_VERSION, SCHEMA_VERSION, SUMMARY_JSON_FILENAME, TOOL_NAME, run_dev_diagnostics_bridge,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempOutDir {
    path: PathBuf,
}

impl TempOutDir {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "broadsword_iw7_h_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test root");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempOutDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn clean_multifile_sources() -> Vec<DevSourceFile> {
    vec![
        DevSourceFile::new(
            "src/math.rs",
            "pub fn compute_sum(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        ),
        DevSourceFile::new(
            "src/main.rs",
            "pub fn entry(x: i32) -> i32 {\n    compute_sum(x, 1)\n}\n",
        ),
        DevSourceFile::new(
            "scripts/helper.py",
            "def scale(value, factor):\n    return value * factor\n\ndef main():\n    return scale(2, 3)\n",
        ),
        DevSourceFile::new(
            "config/settings.json",
            "{\n  \"mode\": \"audit\",\n  \"strict\": true\n}\n",
        ),
    ]
}

fn parse_strict_json(src: &str) -> JsonValue {
    JsonValue::parse(src, 4 * 1024 * 1024, 64).expect("valid JSON output")
}

#[test]
fn happy_path_writes_deterministic_artifacts_and_wires_asset_db_graph() {
    let tmp = TempOutDir::new("happy");
    let out_dir = tmp.path().join("report");
    let spec = DevDiagnosticsSpec::new("clean_studio", clean_multifile_sources());
    let mut db = AssetDb::new();

    let report = run_dev_diagnostics_bridge(&spec, &out_dir, &mut db).expect("audit succeeds");

    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.project_name, "clean_studio");
    assert_eq!(report.file_count, 4);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
    assert_eq!(report.note_count, 0);
    assert!(report.total_symbol_defs >= 3);
    assert!(report.total_symbol_refs >= 2);
    assert!(report.cross_file_reference_count >= 1);
    assert!(report.duplicate_symbols.is_empty());
    assert!(report.unused_functions.is_empty());

    // Verify all three artifacts exist on disk and match returned payloads & digests.
    for (art, expected_text) in [
        (&report.sarif_artifact, &report.sarif_json),
        (&report.hotspot_csv_artifact, &report.hotspot_csv),
        (&report.summary_json_artifact, &report.summary_json),
    ] {
        let on_disk = fs::read_to_string(&art.path).expect("artifact readable");
        assert_eq!(&on_disk, expected_text);
        assert_eq!(art.bytes, on_disk.len());
        assert_eq!(art.sha256, sha256_hex(on_disk.as_bytes()));
    }

    // No stray temp or backup files should remain in out_dir.
    let mut dir_entries: Vec<String> = fs::read_dir(&out_dir)
        .expect("read out_dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    dir_entries.sort();
    assert_eq!(
        dir_entries,
        vec![
            SUMMARY_JSON_FILENAME,
            SARIF_FILENAME,
            HOTSPOT_CSV_FILENAME,
        ]
    );

    // Validate SARIF 2.1.0 structure.
    let sarif = parse_strict_json(&report.sarif_json);
    assert_eq!(
        sarif.get("$schema").and_then(JsonValue::as_str),
        Some(SARIF_SCHEMA_URI)
    );
    assert_eq!(
        sarif.get("version").and_then(JsonValue::as_str),
        Some(SARIF_VERSION)
    );
    let runs = sarif
        .get("runs")
        .and_then(JsonValue::as_array)
        .expect("runs array");
    assert_eq!(runs.len(), 1);
    let driver_name = runs[0]
        .get("tool")
        .and_then(|t| t.get("driver"))
        .and_then(|d| d.get("name"))
        .and_then(JsonValue::as_str);
    assert_eq!(driver_name, Some(TOOL_NAME));
    assert_eq!(
        runs[0]
            .get("artifacts")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(4)
    );
    assert_eq!(
        runs[0]
            .get("results")
            .and_then(JsonValue::as_array)
            .map(<[JsonValue]>::len),
        Some(0)
    );

    // Validate hotspot CSV header and row count.
    let csv_lines: Vec<&str> = report.hotspot_csv.lines().collect();
    assert_eq!(csv_lines.len(), 5);
    assert!(csv_lines[0].starts_with("path,language,bytes,lines,chars,utf16_units,has_bom,"));
    assert!(csv_lines[0].ends_with(",error_count,warning_count,note_count,hotspot_score"));

    // Validate summary JSON.
    let summary = parse_strict_json(&report.summary_json);
    assert_eq!(
        summary.get("schema").and_then(JsonValue::as_str),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(
        summary.get("file_count").and_then(JsonValue::as_u64),
        Some(4)
    );
    assert_eq!(
        summary
            .get("artifacts")
            .and_then(|a| a.get("sarif"))
            .and_then(|s| s.get("sha256"))
            .and_then(JsonValue::as_str),
        Some(report.sarif_artifact.sha256.as_str())
    );

    // Validate AssetDb records, dependency edges, transitive dependents, and provenance.
    assert_eq!(db.asset_count(), 7); // 4 sources + 3 artifacts
    let sarif_rec = db
        .get_by_uri(&report.sarif_artifact.asset_uri)
        .expect("sarif in db");
    let csv_rec = db
        .get_by_uri(&report.hotspot_csv_artifact.asset_uri)
        .expect("csv in db");
    let sum_rec = db
        .get_by_uri(&report.summary_json_artifact.asset_uri)
        .expect("summary in db");
    assert_eq!(sarif_rec.payload.as_slice(), report.sarif_json.as_bytes());
    assert_eq!(csv_rec.payload.as_slice(), report.hotspot_csv.as_bytes());
    assert_eq!(sum_rec.payload.as_slice(), report.summary_json.as_bytes());

    let sarif_deps = db.dependencies(report.sarif_artifact.asset_id);
    let csv_deps = db.dependencies(report.hotspot_csv_artifact.asset_id);
    let sum_deps = db.dependencies(report.summary_json_artifact.asset_id);
    assert_eq!(sarif_deps.len(), 4);
    assert_eq!(csv_deps.len(), 4);
    assert_eq!(sum_deps.len(), 2);
    assert!(sum_deps.contains(&report.sarif_artifact.asset_id));
    assert!(sum_deps.contains(&report.hotspot_csv_artifact.asset_id));

    let math_src_id = report.source_asset_ids["src/math.rs"];
    let transitive = db.transitive_dependents(math_src_id);
    assert!(transitive.contains(&report.sarif_artifact.asset_id));
    assert!(transitive.contains(&report.hotspot_csv_artifact.asset_id));
    assert!(transitive.contains(&report.summary_json_artifact.asset_id));

    let sum_prov = db
        .provenance(report.summary_json_artifact.asset_id)
        .expect("summary provenance recorded");
    assert_eq!(sum_prov.creator_tool, TOOL_NAME);
    assert_eq!(
        sum_prov.parent_hashes,
        vec![
            report.sarif_artifact.sha256.clone(),
            report.hotspot_csv_artifact.sha256.clone()
        ]
    );
}

#[test]
fn detects_style_indent_eol_todo_complexity_syntax_and_semantic_diagnostics() {
    let tmp = TempOutDir::new("diags");
    let long_comment = format!("// {}  \n", "x".repeat(90));
    let dirty_rs = format!(
        concat!(
            "pub fn branchy(n: i32) -> i32 {{\r\n",
            "\tlet a = n;\n",
            "    // TODO: refactor this block\n",
            "{long_comment}",
            "    let mut s = a;\n",
            "    if a > 0 && s > 0 {{ s += 1; }}\n",
            "    if a > 1 || s > 2 {{ s += 2; }}\n",
            "    if a > 3 {{ s += 3; }}\n",
            "    s\n",
            "}}\n",
            "fn dead_helper() -> i32 {{\n",
            "    42\n",
            "}}\n",
            "pub fn shared_name() -> i32 {{ 1 }}\n",
        ),
        long_comment = long_comment,
    );
    let dup_and_broken_rs = "pub fn shared_name() -> i32 { 2 }\npub fn broken( {\n";
    let inconsistent_space_py =
        "def f(x):\n    y = x + 1\n    if y > 0:\n        z = y + 2\n     w = z + 3\n    return w\n";

    let mut spec = DevDiagnosticsSpec::new(
        "dirty_audit",
        vec![
            DevSourceFile::new("src/dirty.rs", dirty_rs),
            DevSourceFile::new("src/broken.rs", dup_and_broken_rs),
            DevSourceFile::new("scripts/bad_indent.py", inconsistent_space_py),
        ],
    );
    spec.max_line_length = 80;
    spec.max_complexity = 4;

    let mut db = AssetDb::new();
    let report = run_dev_diagnostics_bridge(&spec, tmp.path(), &mut db).expect("audit succeeds");

    let has_rule = |rule_id: &str| report.diagnostics.iter().any(|d| d.rule_id == rule_id);
    assert!(has_rule("style/mixed-line-endings"), "expected mixed EOL");
    assert!(has_rule("style/mixed-indentation"), "expected mixed indent");
    assert!(
        has_rule("style/inconsistent-indentation"),
        "expected inconsistent space indent"
    );
    assert!(has_rule("style/long-line"), "expected long line");
    assert!(
        has_rule("style/trailing-whitespace"),
        "expected trailing whitespace"
    );
    assert!(has_rule("style/todo-marker"), "expected TODO marker");
    assert!(
        has_rule("complexity/high-file-complexity"),
        "expected high complexity"
    );
    assert!(
        has_rule("semantic/duplicate-symbol"),
        "expected duplicate symbol"
    );
    assert!(
        has_rule("semantic/unused-function"),
        "expected unused function"
    );
    assert!(has_rule("syntax/cst-error"), "expected CST syntax error");

    assert!(report.error_count >= 1);
    assert!(report.warning_count >= 4);
    assert!(report.note_count >= 3);
    assert!(
        report
            .duplicate_symbols
            .iter()
            .any(|d| d.name == "shared_name")
    );
    assert!(
        report
            .unused_functions
            .iter()
            .any(|u| u.name == "dead_helper")
    );

    // Hotspot CSV rows must be sorted descending by hotspot_score.
    for pair in report.files.windows(2) {
        assert!(pair[0].hotspot_score >= pair[1].hotspot_score);
    }

    // Verify SARIF contains matching result count and valid schema.
    let sarif = parse_strict_json(&report.sarif_json);
    let sarif_results = sarif
        .get("runs")
        .and_then(JsonValue::as_array)
        .and_then(|runs| runs[0].get("results"))
        .and_then(JsonValue::as_array)
        .expect("sarif results array");
    assert_eq!(sarif_results.len(), report.diagnostics.len());

    // Summary rule counts must sum to total diagnostics.
    let total_from_rules: usize = report.rule_counts.values().sum();
    assert_eq!(
        total_from_rules,
        report.error_count + report.warning_count + report.note_count
    );
}

#[test]
fn output_is_byte_deterministic_and_asset_db_upsert_is_idempotent() {
    let tmp_a = TempOutDir::new("det_a");
    let tmp_b = TempOutDir::new("det_b");

    let sources_a = vec![
        DevSourceFile::new("src/alpha.rs", "pub fn alpha() -> i32 { beta() }\n"),
        DevSourceFile::new("src/beta.rs", "pub fn beta() -> i32 { 7 }\n// FIXME: check\n"),
    ];
    let mut sources_b = sources_a.clone();
    sources_b.reverse();

    let spec_a = DevDiagnosticsSpec::new("det_proj", sources_a);
    let spec_b = DevDiagnosticsSpec::new("det_proj", sources_b);

    let mut db = AssetDb::new();
    let rep_a = run_dev_diagnostics_bridge(&spec_a, tmp_a.path(), &mut db).expect("run A");
    let v_sarif_1 = db
        .get_by_uri(&rep_a.sarif_artifact.asset_uri)
        .unwrap()
        .version;
    let v_csv_1 = db
        .get_by_uri(&rep_a.hotspot_csv_artifact.asset_uri)
        .unwrap()
        .version;
    let v_sum_1 = db
        .get_by_uri(&rep_a.summary_json_artifact.asset_uri)
        .unwrap()
        .version;

    // Re-running into tmp_b with reversed source ordering produces identical bytes and keeps DB versions.
    let rep_b = run_dev_diagnostics_bridge(&spec_b, tmp_b.path(), &mut db).expect("run B");
    assert_eq!(rep_a.sarif_json, rep_b.sarif_json);
    assert_eq!(rep_a.hotspot_csv, rep_b.hotspot_csv);
    assert_eq!(rep_a.summary_json, rep_b.summary_json);
    assert_eq!(rep_a.sarif_artifact.sha256, rep_b.sarif_artifact.sha256);
    assert_eq!(
        rep_a.hotspot_csv_artifact.sha256,
        rep_b.hotspot_csv_artifact.sha256
    );
    assert_eq!(
        rep_a.summary_json_artifact.sha256,
        rep_b.summary_json_artifact.sha256
    );
    assert_eq!(
        db.get_by_uri(&rep_b.sarif_artifact.asset_uri)
            .unwrap()
            .version,
        v_sarif_1
    );
    assert_eq!(
        db.get_by_uri(&rep_b.hotspot_csv_artifact.asset_uri)
            .unwrap()
            .version,
        v_csv_1
    );
    assert_eq!(
        db.get_by_uri(&rep_b.summary_json_artifact.asset_uri)
            .unwrap()
            .version,
        v_sum_1
    );

    // Overwriting an existing report directory succeeds atomically and leaves no temp/backup files.
    let rep_c = run_dev_diagnostics_bridge(&spec_b, tmp_a.path(), &mut db).expect("overwrite");
    assert_eq!(rep_a.sarif_json, rep_c.sarif_json);
    let remaining: Vec<String> = fs::read_dir(tmp_a.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining.len(), 3);
}

#[test]
fn rejects_invalid_specs_oversized_inputs_and_path_traversal_fail_closed() {
    let tmp = TempOutDir::new("invalid");
    let out_dir = tmp.path().join("must_not_exist");
    let base = DevDiagnosticsSpec::new("valid_proj", clean_multifile_sources());

    let mut cases: Vec<(&str, DevDiagnosticsSpec, PathBuf)> = Vec::new();

    for (label, bad_name) in [
        ("empty project name", ""),
        ("dotdot project name", ".."),
        ("traversal project name", "proj..evil"),
        ("slash in project name", "a/b"),
        ("space in project name", "a b"),
        ("dots only project name", "..."),
        ("too long project name", &"a".repeat(65)),
    ] {
        let mut s = base.clone();
        s.project_name = bad_name.to_string();
        cases.push((label, s, out_dir.clone()));
    }

    {
        let mut s = base.clone();
        s.sources.clear();
        cases.push(("empty sources", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_files = 0;
        cases.push(("zero max_files", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_files = MAX_FILES + 1;
        cases.push(("excessive max_files", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_files = 2;
        cases.push(("more files than max_files", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_bytes_per_source = 0;
        cases.push(("zero max_bytes_per_source", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_bytes_per_source = HARD_MAX_FILE_BYTES + 1;
        cases.push(("excessive max_bytes_per_source", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_bytes_per_source = 16;
        s.sources = vec![DevSourceFile::new("src/big.rs", "x".repeat(32))];
        cases.push(("oversized source file", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_line_length = 0;
        cases.push(("zero max_line_length", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_complexity = 0;
        cases.push(("zero max_complexity", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.default_indent_width = 9;
        cases.push(("invalid default_indent_width", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.max_cst_errors_per_file = 0;
        cases.push(("zero max_cst_errors_per_file", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.sources = vec![DevSourceFile::new("src/nul.rs", "let x = 1;\0")];
        cases.push(("nul byte in source", s, out_dir.clone()));
    }
    {
        let mut s = base.clone();
        s.sources
            .push(DevSourceFile::new("src/math.rs", "pub fn dup() {}\n"));
        cases.push(("duplicate source path", s, out_dir.clone()));
    }

    for (label, bad_path) in [
        ("parent traversal", "../escape.rs"),
        ("nested traversal", "src/../../escape.rs"),
        ("absolute posix path", "/etc/passwd.rs"),
        ("windows backslash", r"src\lib.rs"),
        ("dot segment", "src/./lib.rs"),
        ("drive colon", "C:/src/lib.rs"),
        ("control char", "src/bad\n.rs"),
    ] {
        let mut s = base.clone();
        s.sources = vec![DevSourceFile::new(bad_path, "pub fn x() {}\n")];
        cases.push((label, s, out_dir.clone()));
    }

    cases.push((
        "parent dir traversal in out_dir",
        base.clone(),
        tmp.path().join("a").join("..").join("b"),
    ));
    cases.push(("empty out_dir", base, PathBuf::new()));

    let mut db = AssetDb::new();
    for (label, spec, dir) in cases {
        let err = run_dev_diagnostics_bridge(&spec, &dir, &mut db)
            .expect_err(&format!("expected failure for {label}"));
        assert!(
            !err.to_string().is_empty(),
            "error message should be informative for {label}"
        );
    }

    assert_eq!(db.asset_count(), 0, "failed runs must not mutate AssetDb");
    assert!(
        !out_dir.exists(),
        "failed validation must not create output directory"
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlink_out_dir_and_symlink_artifact_targets() {
    use std::os::unix::fs::symlink;

    let tmp = TempOutDir::new("symlink");
    let real_dir = tmp.path().join("real");
    fs::create_dir_all(&real_dir).unwrap();
    let link_dir = tmp.path().join("link_dir");
    symlink(&real_dir, &link_dir).unwrap();

    let spec = DevDiagnosticsSpec::new("sym_test", clean_multifile_sources());
    let mut db = AssetDb::new();

    let err = run_dev_diagnostics_bridge(&spec, &link_dir, &mut db)
        .expect_err("symlink out_dir must fail");
    assert!(matches!(err, DevDiagnosticsError::SymlinkRejected { .. }));
    assert_eq!(db.asset_count(), 0);

    // Now test a symlink artifact file inside a real directory.
    let target_dir = tmp.path().join("out");
    fs::create_dir_all(&target_dir).unwrap();
    let victim = tmp.path().join("victim.json");
    fs::write(&victim, b"do_not_overwrite").unwrap();
    symlink(&victim, target_dir.join(SARIF_FILENAME)).unwrap();

    let err2 = run_dev_diagnostics_bridge(&spec, &target_dir, &mut db)
        .expect_err("symlink target file must fail");
    assert!(matches!(err2, DevDiagnosticsError::SymlinkRejected { .. }));
    assert_eq!(fs::read(&victim).unwrap(), b"do_not_overwrite");
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn rolls_back_disk_artifacts_when_asset_db_dependency_fails() {
    let tmp = TempOutDir::new("rollback");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    let sentinel = b"previous_sarif_sentinel";
    fs::write(out_dir.join(SARIF_FILENAME), sentinel).unwrap();

    let spec = DevDiagnosticsSpec::new("cycle_proj", vec![DevSourceFile::new("src/a.rs", "pub fn a() {}\n")]);
    let mut db = AssetDb::new();

    // Pre-populate source and sarif records with metadata, provenance, and a reverse dependency
    // edge so registering `sarif -> src` fails with CycleDetected.
    let mut src_meta = BTreeMap::new();
    src_meta.insert("origin".to_string(), "seed_src".to_string());
    let src_id = db.upsert(
        "dev://diagnostics/cycle_proj/sources/src/a.rs",
        AssetKind::Script,
        b"old".to_vec(),
        src_meta.clone(),
    );
    let src_version = db.get(src_id).unwrap().version;

    let mut sarif_meta = BTreeMap::new();
    sarif_meta.insert("origin".to_string(), "seed_sarif".to_string());
    let sarif_id = db.upsert(
        format!("dev://diagnostics/cycle_proj/{SARIF_FILENAME}"),
        AssetKind::Generic,
        b"old_sarif".to_vec(),
        sarif_meta.clone(),
    );
    let sarif_prov = ProvenanceRecord::new(
        "seed-tool",
        "0.1.0",
        "seed.v1",
        vec![sha256_hex(b"old")],
        BTreeMap::new(),
    );
    db.set_provenance(sarif_id, sarif_prov.clone())
        .expect("seed sarif provenance");
    let sarif_version = db.get(sarif_id).unwrap().version;

    db.add_dependency(src_id, sarif_id).expect("seed reverse edge");

    let err = run_dev_diagnostics_bridge(&spec, &out_dir, &mut db)
        .expect_err("dependency cycle must fail and roll back");
    assert!(matches!(err, DevDiagnosticsError::AssetDbError(_)));

    // Existing SARIF file must be restored verbatim, and newly created CSV/summary removed.
    assert_eq!(fs::read(out_dir.join(SARIF_FILENAME)).unwrap(), sentinel);
    assert!(!out_dir.join(HOTSPOT_CSV_FILENAME).exists());
    assert!(!out_dir.join(SUMMARY_JSON_FILENAME).exists());

    // Newly created CSV/summary records must have been rolled back from AssetDb.
    assert!(
        db.get_by_uri(&format!("dev://diagnostics/cycle_proj/{HOTSPOT_CSV_FILENAME}"))
            .is_none()
    );
    assert!(
        db.get_by_uri(&format!("dev://diagnostics/cycle_proj/{SUMMARY_JSON_FILENAME}"))
            .is_none()
    );

    // Pre-existing source and SARIF records & pre-existing edges must survive intact.
    let src_after = db
        .get_by_uri("dev://diagnostics/cycle_proj/sources/src/a.rs")
        .expect("pre-existing src record must survive");
    assert_eq!(src_after.id, src_id);
    assert_eq!(src_after.payload.as_slice(), b"old");
    assert_eq!(src_after.metadata, src_meta);
    assert_eq!(src_after.version, src_version);
    assert!(db.provenance(src_id).is_none());

    let sarif_after = db
        .get_by_uri(&format!("dev://diagnostics/cycle_proj/{SARIF_FILENAME}"))
        .expect("pre-existing sarif record must survive");
    assert_eq!(sarif_after.id, sarif_id);
    assert_eq!(sarif_after.payload.as_slice(), b"old_sarif");
    assert_eq!(sarif_after.metadata, sarif_meta);
    assert_eq!(sarif_after.version, sarif_version);
    assert_eq!(db.provenance(sarif_id), Some(&sarif_prov));

    assert_eq!(db.dependencies(src_id), vec![sarif_id]);
    assert_eq!(db.dependents(sarif_id), vec![src_id]);
}

#[test]
fn rollback_preserves_preexisting_planned_edges_and_records_on_late_cycle() {
    let tmp = TempOutDir::new("rollback_edges");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).unwrap();

    fs::write(out_dir.join(SARIF_FILENAME), b"disk_sarif").unwrap();
    fs::write(out_dir.join(HOTSPOT_CSV_FILENAME), b"disk_csv").unwrap();
    fs::write(out_dir.join(SUMMARY_JSON_FILENAME), b"disk_summary").unwrap();

    let spec = DevDiagnosticsSpec::new(
        "late_cycle",
        vec![DevSourceFile::new("src/a.rs", "pub fn a() {}\n")],
    );
    let mut db = AssetDb::new();

    let mut meta = BTreeMap::new();
    meta.insert("seed".to_string(), "1".to_string());

    let src_id = db.upsert(
        "dev://diagnostics/late_cycle/sources/src/a.rs",
        AssetKind::Script,
        b"old_a".to_vec(),
        meta.clone(),
    );
    let sarif_id = db.upsert(
        format!("dev://diagnostics/late_cycle/{SARIF_FILENAME}"),
        AssetKind::Generic,
        b"old_sarif".to_vec(),
        meta.clone(),
    );
    let csv_id = db.upsert(
        format!("dev://diagnostics/late_cycle/{HOTSPOT_CSV_FILENAME}"),
        AssetKind::Generic,
        b"old_csv".to_vec(),
        meta.clone(),
    );
    let summary_id = db.upsert(
        format!("dev://diagnostics/late_cycle/{SUMMARY_JSON_FILENAME}"),
        AssetKind::Generic,
        b"old_summary".to_vec(),
        meta.clone(),
    );

    let seed_prov = ProvenanceRecord::new(
        "seed-tool",
        "0.2.0",
        "seed.v2",
        vec![sha256_hex(b"old_a")],
        BTreeMap::new(),
    );
    db.set_provenance(summary_id, seed_prov.clone()).unwrap();

    // Seed two edges that match the bridge's planned edges plus a reverse edge on summary
    // so the cycle (`summary -> sarif -> src_a -> summary`) occurs only on the late edge.
    db.add_dependency(sarif_id, src_id).unwrap();
    db.add_dependency(csv_id, src_id).unwrap();
    db.add_dependency(src_id, summary_id).unwrap();

    let err = run_dev_diagnostics_bridge(&spec, &out_dir, &mut db)
        .expect_err("late cycle must fail and preserve all pre-existing state");
    assert!(matches!(err, DevDiagnosticsError::AssetDbError(_)));

    assert_eq!(fs::read(out_dir.join(SARIF_FILENAME)).unwrap(), b"disk_sarif");
    assert_eq!(fs::read(out_dir.join(HOTSPOT_CSV_FILENAME)).unwrap(), b"disk_csv");
    assert_eq!(fs::read(out_dir.join(SUMMARY_JSON_FILENAME)).unwrap(), b"disk_summary");

    // Pre-existing planned edges and the reverse edge must all remain intact.
    assert_eq!(db.dependencies(sarif_id), vec![src_id]);
    assert_eq!(db.dependencies(csv_id), vec![src_id]);
    assert_eq!(db.dependencies(src_id), vec![summary_id]);
    assert!(db.dependencies(summary_id).is_empty());

    // Pre-existing payloads, metadata, versions, IDs, and provenance must be unchanged.
    for (id, payload) in [
        (src_id, b"old_a".as_slice()),
        (sarif_id, b"old_sarif".as_slice()),
        (csv_id, b"old_csv".as_slice()),
        (summary_id, b"old_summary".as_slice()),
    ] {
        let rec = db.get(id).expect("record must remain");
        assert_eq!(rec.payload.as_slice(), payload);
        assert_eq!(rec.metadata, meta);
        assert_eq!(rec.version, 1);
    }
    assert_eq!(db.provenance(summary_id), Some(&seed_prov));
}

#[test]
fn enforces_diagnostic_cap_eagerly_for_large_single_and_multi_file_inputs() {
    let tmp = TempOutDir::new("eager_cap");
    let out_dir = tmp.path().join("out");
    let mut db = AssetDb::new();

    // Case 1: single file with repeated trailing whitespace lines exceeding MAX_DIAGNOSTICS_TOTAL.
    let ws_spec = DevDiagnosticsSpec::new(
        "cap_ws",
        vec![DevSourceFile::new("many_ws.txt", " \n".repeat(20_000))],
    );
    let ws_err = run_dev_diagnostics_bridge(&ws_spec, &out_dir, &mut db)
        .expect_err("must reject excessive trailing whitespace diagnostics eagerly");
    assert!(
        matches!(
            ws_err,
            DevDiagnosticsError::TooManyDiagnostics {
                count,
                max: MAX_DIAGNOSTICS_TOTAL
            } if count == MAX_DIAGNOSTICS_TOTAL + 1
        ),
        "expected eager TooManyDiagnostics at cap+1, got {ws_err:?}"
    );

    // Case 2: single line with repeated TODO markers exceeding MAX_DIAGNOSTICS_TOTAL.
    let todo_spec = DevDiagnosticsSpec::new(
        "cap_todo",
        vec![DevSourceFile::new("many_todo.txt", "TODO ".repeat(20_000))],
    );
    let todo_err = run_dev_diagnostics_bridge(&todo_spec, &out_dir, &mut db)
        .expect_err("must reject excessive TODO diagnostics eagerly");
    assert!(
        matches!(
            todo_err,
            DevDiagnosticsError::TooManyDiagnostics {
                count,
                max: MAX_DIAGNOSTICS_TOTAL
            } if count == MAX_DIAGNOSTICS_TOTAL + 1
        ),
        "expected eager TooManyDiagnostics at cap+1, got {todo_err:?}"
    );

    // Case 3: running total across multiple files triggers cap inside the second file's line loop.
    let multi_spec = DevDiagnosticsSpec::new(
        "cap_multi",
        vec![
            DevSourceFile::new("a.txt", "a \n".repeat(MAX_DIAGNOSTICS_TOTAL - 1)),
            DevSourceFile::new("b.txt", "b \n".repeat(50)),
        ],
    );
    let multi_err = run_dev_diagnostics_bridge(&multi_spec, &out_dir, &mut db)
        .expect_err("must reject running total exceeding cap across files");
    assert!(
        matches!(
            multi_err,
            DevDiagnosticsError::TooManyDiagnostics {
                count,
                max: MAX_DIAGNOSTICS_TOTAL
            } if count == MAX_DIAGNOSTICS_TOTAL + 1
        ),
        "expected eager TooManyDiagnostics at cap+1, got {multi_err:?}"
    );

    assert_eq!(db.asset_count(), 0);
    assert!(!out_dir.exists());
}
