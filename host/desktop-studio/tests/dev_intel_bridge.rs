#[path = "../src/dev_intel_bridge.rs"]
mod dev_intel_bridge;

use asset_db::AssetDb;
use desktop_studio::parse_json;
use dev_intel_bridge::{
    DevIntelRequest, MAX_FILES, MAX_FRAME_BUDGET_MS, MAX_SPAN_SAMPLES, MAX_SYMBOL_QUERIES,
    SCHEMA_VERSION, SpanSampleInput, run_dev_intel_snapshot,
};

fn sample_rust_files() -> Vec<(String, String)> {
    vec![
        (
            "src/engine.rs".to_string(),
            "pub struct FrameTimer {\n    pub elapsed_ms: f64,\n}\n\npub fn step_frame(timer: &mut FrameTimer) -> f64 {\n    timer.elapsed_ms += helper_tick();\n    timer.elapsed_ms\n}\n"
                .to_string(),
        ),
        (
            "src/math.rs".to_string(),
            "pub fn helper_tick() -> f64 {\n    1.25\n}\n\nfn unused_scratch() -> f64 {\n    0.0\n}\n"
                .to_string(),
        ),
    ]
}

#[test]
fn indexes_multifile_rust_and_detects_budget_overrun_and_pass() {
    let mut db = AssetDb::new();
    let overrun_req = DevIntelRequest {
        project_name: "demo_studio".to_string(),
        files: sample_rust_files(),
        symbol_queries: vec![
            "FrameTimer".to_string(),
            "step_frame".to_string(),
            "helper_tick".to_string(),
            "missing_symbol".to_string(),
        ],
        frame_budget_ms: 16.6,
        span_samples: vec![
            SpanSampleInput {
                stack: vec!["frame".into(), "physics".into()],
                duration_ms: 4.5,
                frame_index: 0,
            },
            SpanSampleInput {
                stack: vec!["frame".into(), "render".into()],
                duration_ms: 14.0,
                frame_index: 0,
            },
            SpanSampleInput {
                stack: vec!["frame".into(), "physics".into()],
                duration_ms: 3.0,
                frame_index: 1,
            },
            SpanSampleInput {
                stack: vec!["frame".into(), "render".into()],
                duration_ms: 9.0,
                frame_index: 1,
            },
        ],
    };

    let snap = run_dev_intel_snapshot(&overrun_req, &mut db).expect("overrun snapshot succeeds");
    assert_eq!(snap.project_name, "demo_studio");
    assert_eq!(snap.file_count, 2);
    assert!(snap.total_definitions >= 3);
    assert!(snap.total_references >= 3);

    // Check resolved symbols (sorted by query).
    let find = |q: &str| {
        snap.symbol_results
            .iter()
            .find(|r| r.query == q)
            .expect("query result present")
    };
    let ft = find("FrameTimer");
    assert_eq!(ft.definitions.len(), 1);
    assert_eq!(ft.definitions[0].kind, "struct");
    assert_eq!(ft.definitions[0].file, "src/engine.rs");
    assert_eq!(ft.definitions[0].line, 1);

    let sf = find("step_frame");
    assert_eq!(sf.definitions.len(), 1);
    assert_eq!(sf.definitions[0].kind, "function");
    assert_eq!(sf.definitions[0].file, "src/engine.rs");
    assert_eq!(sf.definitions[0].line, 5);

    let ht = find("helper_tick");
    assert_eq!(ht.definitions.len(), 1);
    assert_eq!(ht.definitions[0].kind, "function");
    assert_eq!(ht.definitions[0].file, "src/math.rs");
    assert_eq!(ht.definitions[0].line, 1);
    assert!(ht.reference_count >= 2);

    let missing = find("missing_symbol");
    assert!(missing.definitions.is_empty());
    assert_eq!(missing.reference_count, 0);

    // Frame 0 total = 18.5 ms > 16.6 ms; Frame 1 total = 12.0 ms <= 16.6 ms.
    assert!(snap.profiler.budget_overrun);
    assert_eq!(snap.profiler.frame_count, 2);
    assert_eq!(snap.profiler.overrun_frame_count, 1);
    assert!((snap.profiler.max_frame_ms - 18.5).abs() < 1e-6);
    assert!((snap.profiler.total_frame_ms - 30.5).abs() < 1e-6);
    assert!(snap.profiler.p95_frame_ms >= 18.0);
    assert!(!snap.profiler.folded_profile.is_empty());

    // Published artifacts exist and JSON parses cleanly.
    assert_eq!(snap.json_uri, "dev://intel/demo_studio/snapshot.json");
    assert_eq!(snap.summary_uri, "dev://intel/demo_studio/summary.txt");
    let json_rec = db.get_by_uri(&snap.json_uri).expect("snapshot.json stored");
    let summary_rec = db
        .get_by_uri(&snap.summary_uri)
        .expect("summary.txt stored");
    assert_eq!(json_rec.payload.as_slice(), snap.json_report.as_bytes());
    assert_eq!(summary_rec.payload.as_slice(), snap.summary_text.as_bytes());
    assert_eq!(
        json_rec.metadata.get("schema").map(String::as_str),
        Some(SCHEMA_VERSION)
    );
    assert_eq!(
        json_rec.metadata.get("budget_overrun").map(String::as_str),
        Some("true")
    );
    let parsed = parse_json(&snap.json_report).expect("valid canonical JSON");
    assert_eq!(
        parsed.get("project_name").and_then(|v| v.as_str()),
        Some("demo_studio")
    );
    assert!(snap.summary_text.contains("status=OVERRUN"));

    // Same workload under a larger budget passes cleanly.
    let mut pass_req = overrun_req;
    pass_req.frame_budget_ms = 25.0;
    let pass_snap = run_dev_intel_snapshot(&pass_req, &mut db).expect("pass snapshot succeeds");
    assert!(!pass_snap.profiler.budget_overrun);
    assert_eq!(pass_snap.profiler.overrun_frame_count, 0);
    assert!(pass_snap.profiler.spans.iter().all(|s| !s.exceeds_budget));
    assert!(pass_snap.summary_text.contains("status=PASS"));
}

#[test]
fn asset_db_artifacts_are_deterministic_across_input_order() {
    let files_a = sample_rust_files();
    let mut files_b = files_a.clone();
    files_b.reverse();

    let samples = vec![
        SpanSampleInput {
            stack: vec!["main".into(), "update".into()],
            duration_ms: 2.5,
            frame_index: 0,
        },
        SpanSampleInput {
            stack: vec!["main".into(), "render".into()],
            duration_ms: 6.25,
            frame_index: 0,
        },
    ];

    let req_a = DevIntelRequest {
        project_name: "det-check".to_string(),
        files: files_a,
        symbol_queries: vec![
            "helper_tick".into(),
            "FrameTimer".into(),
            "step_frame".into(),
        ],
        frame_budget_ms: 16.0,
        span_samples: samples.clone(),
    };
    let req_b = DevIntelRequest {
        project_name: "det-check".to_string(),
        files: files_b,
        symbol_queries: vec![
            "step_frame".into(),
            "FrameTimer".into(),
            "helper_tick".into(),
        ],
        frame_budget_ms: 16.0,
        span_samples: samples,
    };

    let mut db = AssetDb::new();
    let snap_a = run_dev_intel_snapshot(&req_a, &mut db).expect("first snapshot");
    let v_json_1 = db.get_by_uri(&snap_a.json_uri).unwrap().version;
    let v_sum_1 = db.get_by_uri(&snap_a.summary_uri).unwrap().version;

    let snap_b = run_dev_intel_snapshot(&req_b, &mut db).expect("second snapshot");
    assert_eq!(snap_a.json_report, snap_b.json_report);
    assert_eq!(snap_a.summary_text, snap_b.summary_text);

    // Idempotent AssetDb upsert preserves version on identical payload/metadata.
    assert_eq!(db.get_by_uri(&snap_b.json_uri).unwrap().version, v_json_1);
    assert_eq!(db.get_by_uri(&snap_b.summary_uri).unwrap().version, v_sum_1);
}

#[test]
fn rejects_invalid_inputs_fail_closed_without_writing_asset_db() {
    let base = DevIntelRequest {
        project_name: "valid_proj".to_string(),
        files: vec![("src/lib.rs".to_string(), "pub fn ok() {}\n".to_string())],
        symbol_queries: vec!["ok".to_string()],
        frame_budget_ms: 16.6,
        span_samples: vec![SpanSampleInput {
            stack: vec!["frame".into()],
            duration_ms: 1.0,
            frame_index: 0,
        }],
    };

    let mut invalid_cases: Vec<(&str, DevIntelRequest)> = Vec::new();

    for (label, bad_name) in [
        ("empty name", ""),
        ("dotdot name", ".."),
        ("traversal name", "a..b"),
        ("slash in name", "a/b"),
        ("space in name", "a b"),
        ("punctuation only", "..."),
    ] {
        let mut r = base.clone();
        r.project_name = bad_name.to_string();
        invalid_cases.push((label, r));
    }

    for (label, bad_budget) in [
        ("nan budget", f64::NAN),
        ("inf budget", f64::INFINITY),
        ("neg inf budget", f64::NEG_INFINITY),
        ("zero budget", 0.0),
        ("negative budget", -4.0),
        ("huge budget", MAX_FRAME_BUDGET_MS + 1.0),
    ] {
        let mut r = base.clone();
        r.frame_budget_ms = bad_budget;
        invalid_cases.push((label, r));
    }

    for (label, bad_path) in [
        ("parent traversal", "../secret.rs"),
        ("nested traversal", "src/../../secret.rs"),
        ("absolute posix path", "/etc/passwd.rs"),
        ("windows separator", r"src\lib.rs"),
        ("dot segment", "src/./lib.rs"),
        ("drive colon", "C:/src/lib.rs"),
        ("unsupported extension", "src/notes.txt"),
    ] {
        let mut r = base.clone();
        r.files = vec![(bad_path.to_string(), "pub fn x() {}\n".to_string())];
        invalid_cases.push((label, r));
    }

    {
        let mut r = base.clone();
        r.files
            .push(("src/lib.rs".to_string(), "pub fn dup() {}\n".to_string()));
        invalid_cases.push(("duplicate path", r));
    }
    {
        let mut r = base.clone();
        r.files = (0..=MAX_FILES)
            .map(|i| (format!("src/f{i}.rs"), String::new()))
            .collect();
        invalid_cases.push(("too many files", r));
    }
    {
        let mut r = base.clone();
        r.symbol_queries = vec!["s".to_string(); MAX_SYMBOL_QUERIES + 1];
        invalid_cases.push(("too many queries", r));
    }
    {
        let mut r = base.clone();
        r.span_samples = vec![
            SpanSampleInput {
                stack: vec!["f".into()],
                duration_ms: 0.1,
                frame_index: 0,
            };
            MAX_SPAN_SAMPLES + 1
        ];
        invalid_cases.push(("too many spans", r));
    }
    {
        let mut r = base.clone();
        r.span_samples = vec![SpanSampleInput {
            stack: vec!["a;b".into()],
            duration_ms: 1.0,
            frame_index: 0,
        }];
        invalid_cases.push(("semicolon in span", r));
    }
    {
        let mut r = base.clone();
        r.span_samples = vec![SpanSampleInput {
            stack: vec!["frame".into()],
            duration_ms: f64::NAN,
            frame_index: 0,
        }];
        invalid_cases.push(("nan span duration", r));
    }
    {
        let mut r = base.clone();
        r.span_samples = vec![SpanSampleInput {
            stack: vec![],
            duration_ms: 1.0,
            frame_index: 0,
        }];
        invalid_cases.push(("empty span stack", r));
    }

    let mut db = AssetDb::new();
    for (label, req) in invalid_cases {
        let res = run_dev_intel_snapshot(&req, &mut db);
        assert!(res.is_err(), "expected failure for case: {label}");
    }
    assert_eq!(db.asset_count(), 0, "failed calls must not mutate AssetDb");
}
