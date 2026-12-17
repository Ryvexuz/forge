use std::fs;
use std::path::PathBuf;

use sim_studio::{FaultTarget, SimStudioApp};

#[test]
fn sim_studio_runs_all_five_benchmarks_end_to_end() {
    let report = SimStudioApp::run_all_benchmarks(None).expect("all 5 benchmarks must pass");
    assert_eq!(report.benchmarks.len(), 5);
    assert_eq!(report.passed_count(), 5);
    assert!(report.all_passed());
    assert!(report.total_ms >= 0.0 && report.total_ms.is_finite());

    let targets: Vec<FaultTarget> = report.benchmarks.iter().map(|b| b.target).collect();
    assert_eq!(targets, FaultTarget::ALL);
    for b in &report.benchmarks {
        assert!(b.passed, "{} did not pass", b.target);
        assert!(!b.summary.is_empty(), "{} summary is empty", b.target);
        if b.target == FaultTarget::MatrixLang {
            assert!(
                b.summary
                    .contains("pass50_db=-0.034 stop220_atten_db=63.24")
            );
            assert!(b.summary.contains("rgba_bytes=288000"));
        }
    }
}

#[test]
fn sim_studio_fault_injection_fails_closed_for_every_solver() {
    for target in FaultTarget::ALL {
        let roundtrip = FaultTarget::parse(target.as_str()).expect("canonical name parses");
        assert_eq!(roundtrip, target);

        let err = SimStudioApp::run_all_benchmarks(Some(target))
            .expect_err("injected fault must fail closed");
        assert_eq!(
            err.target(),
            Some(target),
            "fault for {target} must attribute failure to {target}, got {err}"
        );
    }

    assert!(FaultTarget::parse("unknown-solver").is_err());
}

#[test]
fn sim_studio_manifest_respects_adr_0004_boundaries() {
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let raw = fs::read_to_string(&manifest_path).expect("read sim-studio Cargo.toml");

    let allowed_deps = [
        ("fem", "../fem"),
        ("cfd", "../cfd"),
        ("multiphysics", "../multiphysics"),
        ("block-sim", "../block-sim"),
        ("matrix-lang", "../matrix-lang"),
    ];

    let mut section = String::new();
    let mut seen_deps = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed.to_string();
            continue;
        }
        if section == "[dependencies]" || section == "[dev-dependencies]" {
            assert_eq!(
                section,
                "[dependencies]",
                "line {}: unexpected dev-dependency {trimmed}",
                idx + 1
            );
            let (name, spec) = trimmed
                .split_once('=')
                .expect("dependency line must contain '='");
            let name = name.trim();
            let spec = spec.trim();

            assert!(
                !spec.contains("core/")
                    && !spec.contains("platform/")
                    && !spec.contains("domains/")
                    && !spec.contains("host/")
                    && !spec.contains("groups/"),
                "cross-domain, host, platform, or core path forbidden in sim-studio: {trimmed}"
            );
            let expected_path = allowed_deps
                .iter()
                .find(|&&(k, _)| k == name)
                .map(|&(_, p)| p)
                .unwrap_or_else(|| panic!("unexpected external or cross-group dependency: {name}"));
            assert!(
                spec.contains(&format!("path = \"{expected_path}\"")),
                "dependency {name} must use sibling path {expected_path}, got {spec}"
            );
            seen_deps.push(name.to_string());
        }
    }

    assert_eq!(seen_deps.len(), allowed_deps.len());
    for (expected, _) in allowed_deps {
        assert!(
            seen_deps.iter().any(|d| d == expected),
            "missing expected sibling dependency {expected}"
        );
    }
}

#[test]
fn sim_studio_suite_with_fields_produces_real_cfd_and_thermal_snapshots() {
    let out = SimStudioApp::run_suite_with_fields(None).expect("full suite with fields must pass");
    assert!(out.report.all_passed());
    assert_eq!(out.report.passed_count(), 5);

    let kv = out.report.to_kv_report();
    assert!(kv.contains("suite=all_5_passed"));
    assert!(kv.contains("fem=ok;cfd=ok;multiphysics=ok;block_sim=ok;matrix_lang=ok"));
    assert!(!kv.contains("not_run"));

    let json = out.report.to_json();
    assert!(json.contains("\"all_passed\": true"));
    assert!(json.contains("\"passed_count\": 5"));
    assert!(json.contains("\"target\": \"cfd\""));
    assert!(json.contains("\"target\": \"multiphysics\""));

    // Verify real CFD 2D field snapshot.
    assert_eq!(out.cfd_field.nx, 24);
    assert_eq!(out.cfd_field.ny, 24);
    assert_eq!(out.cfd_field.speed.len(), 24 * 24);
    assert_eq!(out.cfd_field.pressure.len(), 24 * 24);
    assert!(out.cfd_field.max_div <= 1e-5);
    assert!(out.cfd_field.max_speed > 0.2 && out.cfd_field.max_speed <= 1.2);
    assert!(out.cfd_field.max_pressure > out.cfd_field.min_pressure);

    // Verify real Multiphysics 3D thermal-elastic field snapshot.
    assert_eq!(out.thermal_field.nx, 8);
    assert_eq!(out.thermal_field.ny, 4);
    assert_eq!(out.thermal_field.slice_temperatures_k.len(), 9 * 5);
    assert_eq!(out.thermal_field.slice_von_mises_pa.len(), 9 * 5);
    assert!((out.thermal_field.min_temp_k - 300.0).abs() < 1e-6);
    assert!(out.thermal_field.max_temp_k >= 420.0);
    assert!(out.thermal_field.max_von_mises_pa > 1e6);
    assert!(out.thermal_field.max_disp_m > 0.0);

    // Field snapshot fault injection must fail closed.
    assert_eq!(
        SimStudioApp::default_cfd_field(true).unwrap_err().target(),
        Some(FaultTarget::Cfd)
    );
    assert_eq!(
        SimStudioApp::default_multiphysics_thermal(true)
            .unwrap_err()
            .target(),
        Some(FaultTarget::Multiphysics)
    );
    assert_eq!(
        SimStudioApp::run_suite_with_fields(Some(FaultTarget::Cfd))
            .unwrap_err()
            .target(),
        Some(FaultTarget::Cfd)
    );
}

#[test]
fn first_failing_target_reports_first_failed_or_missing_benchmark() {
    use sim_studio::{BenchmarkResult, BenchmarkSuiteReport};

    let make = |target: FaultTarget, passed: bool| BenchmarkResult {
        target,
        passed,
        duration_ms: 1.0,
        summary: String::new(),
    };

    let cfd_failed = BenchmarkSuiteReport {
        benchmarks: vec![
            make(FaultTarget::Fem, true),
            make(FaultTarget::Cfd, false),
            make(FaultTarget::Multiphysics, false),
            make(FaultTarget::BlockSim, true),
            make(FaultTarget::MatrixLang, true),
        ],
        total_ms: 5.0,
    };
    assert_eq!(cfd_failed.first_failing_target(), Some(FaultTarget::Cfd));

    let missing_mp = BenchmarkSuiteReport {
        benchmarks: vec![
            make(FaultTarget::Fem, true),
            make(FaultTarget::Cfd, true),
            make(FaultTarget::BlockSim, true),
            make(FaultTarget::MatrixLang, true),
        ],
        total_ms: 4.0,
    };
    assert_eq!(
        missing_mp.first_failing_target(),
        Some(FaultTarget::Multiphysics)
    );

    let all_ok = BenchmarkSuiteReport {
        benchmarks: FaultTarget::ALL
            .into_iter()
            .map(|t| make(t, true))
            .collect(),
        total_ms: 5.0,
    };
    assert_eq!(all_ok.first_failing_target(), None);
}
