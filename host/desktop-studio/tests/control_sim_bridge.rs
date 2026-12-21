//! Integration tests for IW6-G: Sim Control Systems <-> Engineering Telemetry Bridge.

#[path = "../src/control_sim_bridge.rs"]
mod control_sim_bridge;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use block_sim::pid_controller::PidGains;
use control_sim_bridge::{
    CONTROL_SIM_SCHEMA, ComplianceSpec, ControlMode, ControlSimBridgeError, ControlSimBridgeReport,
    ControlSimBridgeSpec, FrequencyGridSpec, MAX_BODE_POINTS, MAX_SAMPLES, PLOT_HEIGHT, PLOT_WIDTH,
    StabilityStatus, TransferFunctionSpec, run_control_sim_bridge, study_uri_prefix,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("iw6g_{tag}_{pid}_{nanos}_{seq}"));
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

fn stable_pid_spec(study_name: &str) -> ControlSimBridgeSpec {
    ControlSimBridgeSpec {
        study_name: study_name.to_string(),
        plant: TransferFunctionSpec::new(vec![1.0], vec![1.0, 2.0, 1.0]),
        feedback: None,
        mode: ControlMode::closed_loop_pid(2.5, 1.5, 0.4),
        dt: 0.02,
        duration_s: 12.0,
        bode_grid: FrequencyGridSpec {
            w_min: 1e-2,
            w_max: 1e3,
            points: 240,
        },
        compliance: ComplianceSpec {
            require_stable: true,
            settling_band_fraction: 0.02,
            rise_low_fraction: 0.10,
            rise_high_fraction: 0.90,
            max_rise_time_s: Some(3.0),
            max_overshoot_pct: Some(25.0),
            max_settling_time_s: Some(8.0),
            max_steady_state_error: Some(0.02),
            min_gain_margin_db: Some(6.0),
            min_phase_margin_deg: Some(30.0),
        },
    }
}

fn assert_valid_png_artifact(report: &ControlSimBridgeReport) {
    let bytes = fs::read(&report.plot_png.path).expect("read png file");
    assert_eq!(bytes.len(), report.plot_png.size_bytes);
    assert_eq!(sha256_hex(&bytes), report.plot_png.sha256);

    let decoded = decode_png_raw(&bytes, &DecodeLimits::standard_4k()).expect("decode png");
    assert_eq!((decoded.width, decoded.height), (PLOT_WIDTH, PLOT_HEIGHT));
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);

    let distinct: BTreeSet<[u8; 4]> = decoded.data.as_chunks::<4>().0.iter().copied().collect();
    assert!(
        distinct.len() >= 6,
        "summary plot PNG should contain rich visual elements, got {} colors",
        distinct.len()
    );
}

fn assert_asset_db_registration(report: &ControlSimBridgeReport, db: &AssetDb) {
    let prefix = study_uri_prefix(&report.study_name);
    assert_eq!(report.csv.uri, format!("{prefix}/timeseries.csv"));
    assert_eq!(report.plot_png.uri, format!("{prefix}/summary.png"));
    assert_eq!(
        report.telemetry_json.uri,
        format!("{prefix}/telemetry.json")
    );

    let csv_rec = db.get(report.csv.asset_id).expect("csv record");
    let png_rec = db.get(report.plot_png.asset_id).expect("png record");
    let json_rec = db
        .get(report.telemetry_json.asset_id)
        .expect("json record");

    assert_eq!(csv_rec.kind, AssetKind::Generic);
    assert_eq!(png_rec.kind, AssetKind::Texture);
    assert_eq!(json_rec.kind, AssetKind::Generic);

    assert_eq!(csv_rec.payload.as_slice(), fs::read(&report.csv.path).unwrap());
    assert_eq!(
        png_rec.payload.as_slice(),
        fs::read(&report.plot_png.path).unwrap()
    );
    assert_eq!(
        json_rec.payload.as_slice(),
        fs::read(&report.telemetry_json.path).unwrap()
    );
    assert_eq!(
        json_rec.payload.as_slice(),
        report.telemetry_json_text.as_bytes()
    );

    assert_eq!(
        db.dependencies(report.plot_png.asset_id),
        vec![report.csv.asset_id]
    );
    let mut expected_json_deps = vec![report.csv.asset_id, report.plot_png.asset_id];
    expected_json_deps.sort_unstable();
    assert_eq!(
        db.dependencies(report.telemetry_json.asset_id),
        expected_json_deps
    );
    let mut expected_csv_deps = vec![report.plot_png.asset_id, report.telemetry_json.asset_id];
    expected_csv_deps.sort_unstable();
    assert_eq!(
        db.transitive_dependents(report.csv.asset_id),
        expected_csv_deps
    );

    assert_eq!(
        json_rec.metadata.get("schema").map(String::as_str),
        Some(CONTROL_SIM_SCHEMA)
    );
    assert_eq!(
        json_rec.metadata.get("stability").map(String::as_str),
        Some(report.stability_status.as_str())
    );
    assert_eq!(
        json_rec.metadata.get("compliant").map(String::as_str),
        Some(if report.compliance.compliant {
            "true"
        } else {
            "false"
        })
    );
}

#[test]
fn closed_loop_pid_stable_study_exports_and_registers_artifacts() {
    let dir = TempDir::new("stable_pid");
    let mut db = AssetDb::new();
    let spec = stable_pid_spec("servo_pid_nominal");

    let report = run_control_sim_bridge(&spec, dir.path(), &mut db).expect("bridge succeeds");

    assert_eq!(report.study_name, "servo_pid_nominal");
    assert_eq!(report.mode, "closed_loop_pid");
    assert_eq!(report.plant_order, 2);
    assert_eq!(report.stability_status, StabilityStatus::Stable);
    assert!(report.is_stable);
    assert_eq!(report.routh.rhp_roots, 0);
    assert!(!report.routh.marginal);
    assert!(
        report.compliance.compliant,
        "expected nominal PID study to pass compliance: {:?}",
        report.compliance.checks
    );
    assert!(report.step_metrics.steady_state_error.abs() < 0.02);
    assert!(report.step_metrics.rise_time.is_some());
    assert!(report.step_metrics.settling_time.is_some());
    assert!(report.tracking_integrals.iae > 0.0);
    assert!(report.tracking_integrals.ise > 0.0);
    assert!(report.tracking_integrals.itae > 0.0);
    assert!(report.discrete_tracking_integrals.is_some());
    assert_eq!(report.sample_count, 601);
    assert_eq!(report.bode_point_count, 240);

    // Check CSV structure and round-tripped discrete PID values.
    let csv_text = fs::read_to_string(&report.csv.path).expect("read csv");
    let lines: Vec<&str> = csv_text.lines().collect();
    assert_eq!(lines[0], "t,reference,y_step,error,u_control,y_discrete");
    assert_eq!(lines.len(), report.sample_count + 1);
    let last_cols: Vec<&str> = lines.last().unwrap().split(',').collect();
    assert_eq!(last_cols.len(), 6);
    let y_final: f64 = last_cols[2].parse().expect("parse final y_step");
    let y_disc_final: f64 = last_cols[5].parse().expect("parse final y_discrete");
    assert!((y_final - 1.0).abs() < 0.02, "y_final={y_final}");
    assert!(
        (y_disc_final - 1.0).abs() < 0.03,
        "y_disc_final={y_disc_final}"
    );

    // Check JSON key fields and cross-artifact SHA-256 links.
    let json = &report.telemetry_json_text;
    assert!(json.contains(&format!("\"schema\": \"{CONTROL_SIM_SCHEMA}\"")));
    assert!(json.contains("\"study_name\": \"servo_pid_nominal\""));
    assert!(json.contains("\"status\": \"stable\""));
    assert!(json.contains("\"compliant\": true"));
    assert!(json.contains(&format!("\"csv_sha256\": \"{}\"", report.csv.sha256)));
    assert!(json.contains(&format!("\"png_sha256\": \"{}\"", report.plot_png.sha256)));

    assert_valid_png_artifact(&report);
    assert_asset_db_registration(&report, &db);

    // Verify AssetDb persistence round-trip preserves dependency edges.
    let store_dir = dir.path().join("asset_store");
    db.save_to_dir(&store_dir).expect("save asset db");
    let reloaded = AssetDb::load_from_dir(&store_dir).expect("reload asset db");
    assert_eq!(reloaded.asset_count(), 3);
    assert_asset_db_registration(&report, &reloaded);
}

#[test]
fn unstable_open_loop_plant_detected_by_routh_hurwitz() {
    let dir = TempDir::new("unstable_open_loop");
    let mut db = AssetDb::new();
    let spec = ControlSimBridgeSpec {
        study_name: "inverted_pendulum_ol".to_string(),
        // G(s) = 1 / (s^2 - 1) has poles at +1 and -1.
        plant: TransferFunctionSpec::new(vec![1.0], vec![1.0, 0.0, -1.0]),
        feedback: None,
        mode: ControlMode::OpenLoopPlant,
        dt: 0.02,
        duration_s: 2.0,
        bode_grid: FrequencyGridSpec::default(),
        compliance: ComplianceSpec::default(),
    };

    let report = run_control_sim_bridge(&spec, dir.path(), &mut db).expect("bridge reports unstable");
    assert_eq!(report.mode, "open_loop_plant");
    assert_eq!(report.stability_status, StabilityStatus::Unstable);
    assert!(!report.is_stable);
    assert_eq!(report.routh.rhp_roots, 1);
    assert!(!report.compliance.compliant);
    assert!(report.discrete_tracking_integrals.is_none());

    let stab_check = report
        .compliance
        .checks
        .iter()
        .find(|c| c.name == "stability_routh_hurwitz")
        .expect("stability check present");
    assert!(!stab_check.passed);

    // Open-loop CSV leaves discrete PID columns empty.
    let csv_text = fs::read_to_string(&report.csv.path).expect("read csv");
    let first_data = csv_text.lines().nth(1).expect("first data line");
    assert!(first_data.ends_with(",,"));

    assert_valid_png_artifact(&report);
    assert_asset_db_registration(&report, &db);
}

#[test]
fn destabilizing_pid_gain_on_third_order_plant_detected_as_unstable() {
    let dir = TempDir::new("unstable_pid_cl");
    let mut db = AssetDb::new();
    // For G(s) = 1 / (s + 1)^3, critical proportional gain is K_cr = 8.0.
    // Using kp = 12.0 drives a complex pole pair into the RHP.
    let spec = ControlSimBridgeSpec {
        study_name: "third_order_unstable_p".to_string(),
        plant: TransferFunctionSpec::new(vec![1.0], vec![1.0, 3.0, 3.0, 1.0]),
        feedback: None,
        mode: ControlMode::closed_loop_pid(12.0, 0.0, 0.0),
        dt: 0.02,
        duration_s: 3.0,
        bode_grid: FrequencyGridSpec {
            w_min: 1e-1,
            w_max: 1e2,
            points: 300,
        },
        compliance: ComplianceSpec::default(),
    };

    let report = run_control_sim_bridge(&spec, dir.path(), &mut db).expect("bridge runs");
    assert_eq!(report.stability_status, StabilityStatus::Unstable);
    assert!(!report.is_stable);
    assert_eq!(report.routh.rhp_roots, 2);
    assert!(!report.compliance.compliant);

    let gm = report.margins.gain_margin_db.expect("gain margin exists");
    let pm = report.margins.phase_margin_deg.expect("phase margin exists");
    assert!(gm < 0.0, "expected negative gain margin, got {gm}");
    assert!(pm < 0.0, "expected negative phase margin, got {pm}");

    assert_valid_png_artifact(&report);
    assert_asset_db_registration(&report, &db);
}

#[test]
fn marginally_stable_oscillator_fails_strict_stability_compliance() {
    let dir = TempDir::new("marginal_oscillator");
    let mut db = AssetDb::new();
    // G(s) = 4 / (s^2 + 4) has imaginary-axis poles at +/- 2j.
    let spec = ControlSimBridgeSpec {
        study_name: "undamped_oscillator".to_string(),
        plant: TransferFunctionSpec::new(vec![4.0], vec![1.0, 0.0, 4.0]),
        feedback: None,
        mode: ControlMode::OpenLoopPlant,
        dt: 0.02,
        duration_s: 6.0,
        bode_grid: FrequencyGridSpec::default(),
        compliance: ComplianceSpec::default(),
    };

    let report = run_control_sim_bridge(&spec, dir.path(), &mut db).expect("bridge runs");
    assert_eq!(report.stability_status, StabilityStatus::Marginal);
    assert!(!report.is_stable);
    assert_eq!(report.routh.rhp_roots, 0);
    assert!(report.routh.marginal);
    assert!(!report.compliance.compliant);
    assert_valid_png_artifact(&report);
}

#[test]
fn step_response_compliance_pass_and_fail_thresholds() {
    let dir_pass = TempDir::new("spec_pass");
    let dir_fail = TempDir::new("spec_fail");
    let mut db = AssetDb::new();

    // Underdamped plant: G(s) = 4 / (s^2 + 1.2s + 4) (zeta = 0.3, OS ~= 37%).
    let plant = TransferFunctionSpec::new(vec![4.0], vec![1.0, 1.2, 4.0]);

    let relaxed = ControlSimBridgeSpec {
        study_name: "underdamped_relaxed".to_string(),
        plant: plant.clone(),
        feedback: None,
        mode: ControlMode::OpenLoopPlant,
        dt: 0.01,
        duration_s: 12.0,
        bode_grid: FrequencyGridSpec::default(),
        compliance: ComplianceSpec {
            require_stable: true,
            settling_band_fraction: 0.02,
            rise_low_fraction: 0.10,
            rise_high_fraction: 0.90,
            max_rise_time_s: Some(2.0),
            max_overshoot_pct: Some(45.0),
            max_settling_time_s: Some(10.0),
            max_steady_state_error: Some(0.05),
            min_gain_margin_db: None,
            min_phase_margin_deg: None,
        },
    };
    let r_pass = run_control_sim_bridge(&relaxed, dir_pass.path(), &mut db).expect("relaxed runs");
    assert!(r_pass.is_stable);
    assert!(r_pass.compliance.compliant);
    assert!(r_pass.step_metrics.percent_overshoot > 30.0);

    let strict = ControlSimBridgeSpec {
        study_name: "underdamped_strict".to_string(),
        plant,
        feedback: None,
        mode: ControlMode::OpenLoopPlant,
        dt: 0.01,
        duration_s: 12.0,
        bode_grid: FrequencyGridSpec::default(),
        compliance: ComplianceSpec {
            require_stable: true,
            settling_band_fraction: 0.02,
            rise_low_fraction: 0.10,
            rise_high_fraction: 0.90,
            max_rise_time_s: Some(0.1),
            max_overshoot_pct: Some(5.0),
            max_settling_time_s: Some(1.0),
            max_steady_state_error: Some(0.05),
            min_gain_margin_db: None,
            min_phase_margin_deg: None,
        },
    };
    let r_fail = run_control_sim_bridge(&strict, dir_fail.path(), &mut db).expect("strict runs");
    assert!(r_fail.is_stable);
    assert!(!r_fail.compliance.compliant);

    let failed_names: BTreeSet<&str> = r_fail
        .compliance
        .checks
        .iter()
        .filter(|c| !c.passed)
        .map(|c| c.name.as_str())
        .collect();
    assert!(failed_names.contains("max_rise_time_s"));
    assert!(failed_names.contains("max_overshoot_pct"));
    assert!(failed_names.contains("max_settling_time_s"));
    assert!(!failed_names.contains("stability_routh_hurwitz"));
}

#[test]
fn outputs_are_byte_deterministic_across_repeated_runs() {
    let dir_a = TempDir::new("det_a");
    let dir_b = TempDir::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let spec = stable_pid_spec("deterministic_check");

    let run_a = run_control_sim_bridge(&spec, dir_a.path(), &mut db_a).expect("run a");
    let run_b = run_control_sim_bridge(&spec, dir_b.path(), &mut db_b).expect("run b");

    assert_eq!(run_a.csv.sha256, run_b.csv.sha256);
    assert_eq!(run_a.plot_png.sha256, run_b.plot_png.sha256);
    assert_eq!(run_a.telemetry_json.sha256, run_b.telemetry_json.sha256);
    assert_eq!(
        fs::read(&run_a.csv.path).unwrap(),
        fs::read(&run_b.csv.path).unwrap()
    );
    assert_eq!(
        fs::read(&run_a.plot_png.path).unwrap(),
        fs::read(&run_b.plot_png.path).unwrap()
    );
    assert_eq!(
        fs::read(&run_a.telemetry_json.path).unwrap(),
        fs::read(&run_b.telemetry_json.path).unwrap()
    );

    // Re-running into the same AssetDb leaves record versions at 1.
    let run_a2 = run_control_sim_bridge(&spec, dir_a.path(), &mut db_a).expect("run a2");
    assert_eq!(run_a2.csv.asset_id, run_a.csv.asset_id);
    assert_eq!(db_a.get(run_a.csv.asset_id).unwrap().version, 1);
    assert_eq!(db_a.get(run_a.plot_png.asset_id).unwrap().version, 1);
    assert_eq!(db_a.get(run_a.telemetry_json.asset_id).unwrap().version, 1);
}

#[test]
fn actuator_limits_clamp_discrete_pid_effort_and_non_unity_feedback_works() {
    let dir = TempDir::new("limits_and_fb");
    let mut db = AssetDb::new();

    let mut sat_spec = stable_pid_spec("saturated_actuator");
    sat_spec.mode = ControlMode::ClosedLoopPid {
        gains: PidGains::new(10.0, 2.0, 0.5),
        derivative_filter_n: 12.0,
        feedback_sign: -1.0,
        output_limits: Some((-1.5, 1.5)),
    };
    let sat_report = run_control_sim_bridge(&sat_spec, dir.path(), &mut db).expect("sat run");
    let csv_text = fs::read_to_string(&sat_report.csv.path).expect("read sat csv");
    for line in csv_text.lines().skip(1) {
        let u: f64 = line.split(',').nth(4).unwrap().parse().unwrap();
        assert!(
            (-1.5..=1.5).contains(&u),
            "control output u={u} exceeded limits"
        );
    }

    let mut fb_spec = stable_pid_spec("filtered_sensor_fb");
    fb_spec.feedback = Some(TransferFunctionSpec::new(vec![1.0], vec![0.1, 1.0]));
    let fb_report = run_control_sim_bridge(&fb_spec, dir.path(), &mut db).expect("fb run");
    assert!(fb_report.is_stable);
    assert_eq!(fb_report.closed_loop_order, fb_report.plant_order + 3);
    assert!(fb_report.discrete_tracking_integrals.is_none());
    assert_asset_db_registration(&fb_report, &db);
}

#[test]
fn fail_closed_validation_rejects_bad_inputs_without_side_effects() {
    let dir = TempDir::new("validation");
    let mut db = AssetDb::new();

    let assert_rejected =
        |spec: &ControlSimBridgeSpec,
         out_dir: &Path,
         db: &mut AssetDb,
         label: &str|
         -> ControlSimBridgeError {
            let err = run_control_sim_bridge(spec, out_dir, db)
                .expect_err(&format!("expected rejection for case '{label}'"));
            assert_eq!(
                db.asset_count(),
                0,
                "case '{label}' must not publish assets on failure"
            );
            if out_dir.exists() {
                let entries = fs::read_dir(out_dir).expect("read dir").count();
                assert_eq!(entries, 0, "case '{label}' must not write files on failure");
            }
            err
        };

    let base = stable_pid_spec("valid_name");

    // Unsafe study names.
    for bad_name in [
        "",
        ".hidden",
        "trailing.",
        "a..b",
        "../escape",
        "sub/dir",
        "sub\\dir",
        "bad name",
        "bad\nname",
        "CON",
        "nul.txt",
        "COM1",
        "LPT9.csv",
    ] {
        let mut s = base.clone();
        s.study_name = bad_name.to_string();
        let err = assert_rejected(&s, dir.path(), &mut db, bad_name);
        assert!(matches!(err, ControlSimBridgeError::InvalidStudyName(_)));
    }

    // Overlong study name.
    let mut long_name = base.clone();
    long_name.study_name = "a".repeat(65);
    assert_rejected(&long_name, dir.path(), &mut db, "overlong_name");

    // Unsafe output directory paths.
    assert_rejected(&base, Path::new(""), &mut db, "empty_out_dir");
    assert_rejected(
        &base,
        Path::new("safe/../escape"),
        &mut db,
        "parent_dir_traversal",
    );
    assert_rejected(
        &base,
        Path::new("bad\0dir"),
        &mut db,
        "control_char_out_dir",
    );

    // Non-finite, empty, zero-leading, and improper transfer functions.
    let mut bad_num = base.clone();
    bad_num.plant.num = vec![f64::NAN];
    assert_rejected(&bad_num, dir.path(), &mut db, "nan_num");

    let mut bad_den = base.clone();
    bad_den.plant.den = vec![1.0, f64::INFINITY, 1.0];
    assert_rejected(&bad_den, dir.path(), &mut db, "inf_den");

    let mut empty_num = base.clone();
    empty_num.plant.num = vec![];
    assert_rejected(&empty_num, dir.path(), &mut db, "empty_num");

    let mut zero_lead = base.clone();
    zero_lead.plant.den = vec![0.0, 1.0, 1.0];
    assert_rejected(&zero_lead, dir.path(), &mut db, "zero_leading_den");

    let mut improper = base.clone();
    improper.plant = TransferFunctionSpec::new(vec![1.0, 0.0, 0.0], vec![1.0, 1.0]);
    assert_rejected(&improper, dir.path(), &mut db, "improper_plant");

    // Invalid PID settings.
    let mut nan_gain = base.clone();
    nan_gain.mode = ControlMode::closed_loop_pid(f64::NAN, 0.0, 0.0);
    assert_rejected(&nan_gain, dir.path(), &mut db, "nan_kp");

    let mut bad_filter = base.clone();
    bad_filter.mode = ControlMode::ClosedLoopPid {
        gains: PidGains::new(1.0, 0.5, 0.1),
        derivative_filter_n: 0.0,
        feedback_sign: -1.0,
        output_limits: None,
    };
    assert_rejected(&bad_filter, dir.path(), &mut db, "zero_filter_n");

    let mut bad_sign = base.clone();
    bad_sign.mode = ControlMode::ClosedLoopPid {
        gains: PidGains::new(1.0, 0.0, 0.0),
        derivative_filter_n: 10.0,
        feedback_sign: 0.0,
        output_limits: None,
    };
    assert_rejected(&bad_sign, dir.path(), &mut db, "bad_feedback_sign");

    let mut bad_limits = base.clone();
    bad_limits.mode = ControlMode::ClosedLoopPid {
        gains: PidGains::new(1.0, 0.0, 0.0),
        derivative_filter_n: 10.0,
        feedback_sign: -1.0,
        output_limits: Some((5.0, 2.0)),
    };
    assert_rejected(&bad_limits, dir.path(), &mut db, "inverted_output_limits");

    // Invalid dt, duration, and bounded sample count.
    let mut zero_dt = base.clone();
    zero_dt.dt = 0.0;
    assert_rejected(&zero_dt, dir.path(), &mut db, "zero_dt");

    let mut neg_dur = base.clone();
    neg_dur.duration_s = -1.0;
    assert_rejected(&neg_dur, dir.path(), &mut db, "neg_duration");

    let mut short_dur = base.clone();
    short_dur.dt = 1.0;
    short_dur.duration_s = 0.5;
    assert_rejected(&short_dur, dir.path(), &mut db, "duration_lt_dt");

    let mut too_many = base.clone();
    too_many.dt = 0.001;
    too_many.duration_s = (MAX_SAMPLES as f64 + 10.0) * 0.001;
    assert_rejected(&too_many, dir.path(), &mut db, "exceeds_max_samples");

    // Invalid Bode grid.
    let mut bad_bode = base.clone();
    bad_bode.bode_grid = FrequencyGridSpec {
        w_min: 10.0,
        w_max: 1.0,
        points: 100,
    };
    assert_rejected(&bad_bode, dir.path(), &mut db, "bode_w_min_ge_w_max");

    let mut too_many_bode = base.clone();
    too_many_bode.bode_grid.points = MAX_BODE_POINTS + 1;
    assert_rejected(&too_many_bode, dir.path(), &mut db, "exceeds_max_bode_points");

    // Invalid compliance parameters.
    let mut bad_band = base.clone();
    bad_band.compliance.settling_band_fraction = 1.0;
    assert_rejected(&bad_band, dir.path(), &mut db, "band_eq_1");

    let mut bad_rise = base.clone();
    bad_rise.compliance.rise_low_fraction = 0.8;
    bad_rise.compliance.rise_high_fraction = 0.2;
    assert_rejected(&bad_rise, dir.path(), &mut db, "rise_inverted");

    let mut neg_os = base.clone();
    neg_os.compliance.max_overshoot_pct = Some(-1.0);
    assert_rejected(&neg_os, dir.path(), &mut db, "neg_overshoot");

    let mut nan_pm = base.clone();
    nan_pm.compliance.min_phase_margin_deg = Some(f64::NAN);
    assert_rejected(&nan_pm, dir.path(), &mut db, "nan_phase_margin");
}
