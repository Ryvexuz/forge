use code_editor::config::{validate_safe_rel_path, EditorConfig, REQUIRED_NUMERIC_KEYS};
use code_editor::EditorError;

fn valid_strict_toml() -> String {
    let d = EditorConfig::default();
    format!(
        "\
node210_file_bytes = {}
node210_open_ms = {}
node210_edit_p99_us = {}
node210_input_present_p99_us = {}
node210_max_stall_ms = {}
node210_measure_edits = {}
node210_warmup_edits = {}
node210_peak_bytes = {}
node210_seed = {}
node210_request_timeout_ms = {}
node210_shutdown_timeout_ms = {}
node210_message_bytes = {}
node210_json_depth = {}
node210_stderr_bytes = {}
node210_max_cursors = {}
node210_max_insert_bytes = {}
node210_host_frame_bytes = {}
node210_file_limit_bytes = {}
node210_header_bytes = {}
node210_trace_cases = {}
node210_trace_steps = {}
node210_fixture_dir = \"scratch/node210/fixtures\"
node210_workspace_dir = \"scratch/node210/workspace\"
node210_fixture_manifest = \"tests/fixtures/README.md\"
",
        d.file_bytes,
        d.open_ms,
        d.edit_p99_us,
        d.input_present_p99_us,
        d.max_stall_ms,
        d.measure_edits,
        d.warmup_edits,
        d.peak_bytes,
        d.seed,
        d.request_timeout_ms,
        d.shutdown_timeout_ms,
        d.message_bytes,
        d.json_depth,
        d.stderr_bytes,
        d.max_cursors,
        d.max_insert_bytes,
        d.host_frame_bytes,
        d.file_limit_bytes,
        d.header_bytes,
        d.trace_cases,
        d.trace_steps,
    )
}

#[test]
fn defaults_match_node210_spec_and_strict_roundtrip() {
    let cfg = EditorConfig::default();
    assert_eq!(cfg.file_bytes, 100_000_000);
    assert_eq!(cfg.open_ms, 2_000);
    assert_eq!(cfg.edit_p99_us, 16_000);
    assert_eq!(cfg.input_present_p99_us, 50_000);
    assert_eq!(cfg.max_stall_ms, 100);
    assert_eq!(cfg.measure_edits, 1_000);
    assert_eq!(cfg.warmup_edits, 100);
    assert_eq!(cfg.peak_bytes, 1_000_000_000);
    assert_eq!(cfg.file_limit_bytes, 200_000_000);
    assert_eq!(REQUIRED_NUMERIC_KEYS.len(), 21);

    let parsed = EditorConfig::from_toml_str_strict(&valid_strict_toml())
        .expect("strict valid config must parse");
    assert_eq!(parsed, cfg);
}

#[test]
fn strict_config_rejects_hostile_inputs() {
    let base = valid_strict_toml();

    // Missing key
    let missing = base.replace("node210_open_ms = 2000\n", "");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&missing),
        Err(EditorError::ConfigError(_))
    ));

    // Duplicate key
    let dup = format!("{base}node210_open_ms = 2000\n");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&dup),
        Err(EditorError::ConfigError(_))
    ));

    // Wrong type
    let wrong_type = base.replace("node210_open_ms = 2000", "node210_open_ms = \"2000\"");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&wrong_type),
        Err(EditorError::ConfigError(_))
    ));

    // Zero value
    let zero_val = base.replace("node210_open_ms = 2000", "node210_open_ms = 0");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&zero_val),
        Err(EditorError::ConfigError(_))
    ));

    // Negative value
    let neg_val = base.replace("node210_open_ms = 2000", "node210_open_ms = -5");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&neg_val),
        Err(EditorError::ConfigError(_))
    ));

    // Overflow u64
    let overflow = base.replace(
        "node210_open_ms = 2000",
        "node210_open_ms = 999999999999999999999999",
    );
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&overflow),
        Err(EditorError::ConfigError(_))
    ));

    // Control characters
    let ctrl = format!("{base}# comment\x07\n");
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&ctrl),
        Err(EditorError::ConfigError(_))
    ));

    // Unsafe path forms
    assert!(validate_safe_rel_path("../escape").is_err());
    assert!(validate_safe_rel_path("a\\..\\b").is_err());
    assert!(validate_safe_rel_path("/abs/path").is_err());
    assert!(validate_safe_rel_path("\\\\server\\share").is_err());
    assert!(validate_safe_rel_path("C:\\Windows").is_err());
    assert!(validate_safe_rel_path("").is_err());

    let bad_path = base.replace(
        "node210_fixture_dir = \"scratch/node210/fixtures\"",
        "node210_fixture_dir = \"../outside\"",
    );
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&bad_path),
        Err(EditorError::ConfigError(_))
    ));

    // file_limit_bytes < file_bytes
    let small_cap = base.replace(
        "node210_file_limit_bytes = 200000000",
        "node210_file_limit_bytes = 1000",
    );
    assert!(matches!(
        EditorConfig::from_toml_str_strict(&small_cap),
        Err(EditorError::ConfigError(_))
    ));
}
