#[path = "common/mod.rs"]
mod common;

use common::{list_ref_areas, load_ref_file, parse_ref_str, ref_dir, EXPECTED_AREAS};
use std::fs;
use std::path::PathBuf;

#[test]
fn fixtures_have_provenance_headers() {
    let dir = ref_dir();
    let found = list_ref_areas(&dir).expect("list .ref fixtures");
    let mut expected: Vec<String> = EXPECTED_AREAS.iter().map(|s| (*s).to_string()).collect();
    expected.sort();
    assert_eq!(found, expected, "unexpected or missing .ref fixture areas");

    for area in &found {
        let parsed = load_ref_file(area)
            .unwrap_or_else(|e| panic!("provenance check failed for `{area}.ref`: {e}"));
        assert_eq!(parsed.headers["format"], "1");
        assert_eq!(parsed.headers["area"], *area);
        assert_eq!(parsed.headers["generator"], "reference/gen_reference.py");
        assert!(!parsed.headers["python"].is_empty());
        assert!(!parsed.headers["numpy"].is_empty());
        assert!(!parsed.headers["mpmath"].is_empty());
        let declared: usize = parsed.headers["cases"].parse().unwrap();
        assert_eq!(
            declared,
            parsed.cases.len(),
            "case count mismatch in `{area}.ref`"
        );
    }
}

#[test]
fn every_fixture_area_has_a_test_file() {
    let dir = ref_dir();
    let found = list_ref_areas(&dir).expect("list .ref fixtures");
    assert!(!found.is_empty());

    let suite_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("ref_suite.rs");
    let suite_src = fs::read_to_string(&suite_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", suite_path.display()));

    for area in &found {
        let fn_marker = format!("fn ref_{area}(");
        let ref_marker = format!("\"{area}\"");
        assert!(
            suite_src.contains(&fn_marker) && suite_src.contains(&ref_marker),
            "fixture area `{area}.ref` is missing test coverage `{fn_marker}` in tests/ref_suite.rs"
        );
    }
}

#[test]
fn provenance_rejects_dropped_case_and_corrupted_headers() {
    let path = ref_dir().join("dense.ref");
    let raw = fs::read_to_string(&path).expect("read dense.ref");

    // 1. Dropping a case without updating `cases=N` must fail.
    let first_case_pos = raw.find("[case ").expect("find first case");
    let second_case_pos = raw[first_case_pos + 1..]
        .find("[case ")
        .map(|p| p + first_case_pos + 1)
        .expect("find second case");
    let dropped = format!("{}{}", &raw[..first_case_pos], &raw[second_case_pos..]);
    let err = parse_ref_str(&dropped, "dense").unwrap_err();
    assert!(
        err.contains("cases count mismatch"),
        "expected cases count mismatch, got `{err}`"
    );

    // 2. Missing required provenance key must fail.
    let no_mpmath: String = raw
        .lines()
        .filter(|l| !l.starts_with("mpmath="))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(parse_ref_str(&no_mpmath, "dense")
        .unwrap_err()
        .contains("missing required provenance header"));

    // 3. Wrong format version or area must fail.
    let bad_format = raw.replacen("format=1", "format=2", 1);
    assert!(parse_ref_str(&bad_format, "dense")
        .unwrap_err()
        .contains("unsupported format"));
    assert!(parse_ref_str(&raw, "sparse")
        .unwrap_err()
        .contains("area mismatch"));

    // 4. CRLF line endings must fail.
    let crlf = raw.replace('\n', "\r\n");
    assert!(parse_ref_str(&crlf, "dense")
        .unwrap_err()
        .contains("LF line endings"));

    // 5. Zero cases header must fail.
    let zero_cases = raw.replacen("cases=", "cases=0\nignored=", 1);
    assert!(parse_ref_str(&zero_cases, "dense").is_err());
}
