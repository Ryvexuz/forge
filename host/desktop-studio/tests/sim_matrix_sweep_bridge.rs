//! Integration tests for IW7-D: Sim Matrix-Lang Parameter Sweep <-> Sim Studio Report Bridge.

#[path = "../src/sim_matrix_sweep_bridge.rs"]
mod sim_matrix_sweep_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use asset_db::{AssetDb, AssetKind, ProvenanceRecord, sha256_hex};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};
use sim_matrix_sweep_bridge::{
    ConvergenceSpec, DEFAULT_PLOT_HEIGHT, DEFAULT_PLOT_WIDTH, MAX_FIXED_PARAMS, MAX_SCRIPT_BYTES,
    MAX_STUDY_NAME_LEN, MAX_SWEEP_STEPS, MIN_PLOT_DIM, OutputReduction, SIM_MATRIX_SWEEP_SCHEMA,
    SimMatrixSweepError, SimMatrixSweepReport, SimMatrixSweepSpec, SweepRange,
    run_sim_matrix_sweep_bridge, study_uri_prefix, validate_study_name,
};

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
        let path = std::env::temp_dir().join(format!("iw7d_{tag}_{pid}_{nanos}_{seq}"));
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

fn dsp_sweep_spec(study_name: &str) -> SimMatrixSweepSpec {
    let mut fixed = BTreeMap::new();
    fixed.insert("fs".to_string(), 128.0);
    fixed.insert("amp".to_string(), 2.0);
    let script = "\
t = linspace(0, 1.0 - 1.0/fs, fs)
sig = amp * sin(2 * pi * freq * t)
spec = fft_mag(sig)
res = mean(abs(sig))
";
    let mut spec = SimMatrixSweepSpec::new(
        study_name,
        "freq",
        SweepRange::Linspace {
            start: 4.0,
            end: 20.0,
            steps: 5,
        },
        script,
        "spec",
    );
    spec.fixed_params = fixed;
    spec.residual_var = Some("res".to_string());
    spec.reduction = OutputReduction::Max;
    spec.plot_width = 640;
    spec.plot_height = 280;
    spec
}

fn assert_valid_png(report: &SimMatrixSweepReport, expected_w: u32, expected_h: u32) {
    let bytes = fs::read(&report.plot_png.path).expect("read png artifact");
    assert_eq!(bytes.len(), report.plot_png.size_bytes);
    assert_eq!(sha256_hex(&bytes), report.plot_png.sha256);

    let decoded = decode_png_raw(&bytes, &DecodeLimits::standard_4k()).expect("decode png");
    assert_eq!((decoded.width, decoded.height), (expected_w, expected_h));
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);

    let distinct: BTreeSet<[u8; 4]> = decoded.data.as_chunks::<4>().0.iter().copied().collect();
    assert!(
        distinct.len() >= 2,
        "rendered plot PNG must contain background and stroke pixels, got {} colors",
        distinct.len()
    );
}

fn assert_asset_db_graph(report: &SimMatrixSweepReport, db: &AssetDb) {
    let prefix = study_uri_prefix(&report.study_name);
    assert_eq!(report.csv.uri, format!("{prefix}/sweep.csv"));
    assert_eq!(report.plot_svg.uri, format!("{prefix}/plot.svg"));
    assert_eq!(report.plot_png.uri, format!("{prefix}/plot.png"));
    assert_eq!(report.report_json.uri, format!("{prefix}/report.json"));

    let csv_rec = db.get(report.csv.asset_id).expect("csv record");
    let svg_rec = db.get(report.plot_svg.asset_id).expect("svg record");
    let png_rec = db.get(report.plot_png.asset_id).expect("png record");
    let json_rec = db.get(report.report_json.asset_id).expect("json record");

    assert_eq!(csv_rec.kind, AssetKind::Generic);
    assert_eq!(svg_rec.kind, AssetKind::Generic);
    assert_eq!(png_rec.kind, AssetKind::Texture);
    assert_eq!(json_rec.kind, AssetKind::Generic);

    assert_eq!(
        csv_rec.payload.as_slice(),
        fs::read(&report.csv.path).expect("read csv")
    );
    assert_eq!(
        svg_rec.payload.as_slice(),
        fs::read(&report.plot_svg.path).expect("read svg")
    );
    assert_eq!(
        png_rec.payload.as_slice(),
        fs::read(&report.plot_png.path).expect("read png")
    );
    assert_eq!(
        json_rec.payload.as_slice(),
        fs::read(&report.report_json.path).expect("read json")
    );

    assert!(db.dependencies(report.csv.asset_id).is_empty());

    let svg_deps: BTreeSet<_> = db.dependencies(report.plot_svg.asset_id).into_iter().collect();
    assert_eq!(svg_deps, BTreeSet::from([report.csv.asset_id]));

    let png_deps: BTreeSet<_> = db.dependencies(report.plot_png.asset_id).into_iter().collect();
    assert_eq!(
        png_deps,
        BTreeSet::from([report.csv.asset_id, report.plot_svg.asset_id])
    );

    let json_deps: BTreeSet<_> = db
        .dependencies(report.report_json.asset_id)
        .into_iter()
        .collect();
    assert_eq!(
        json_deps,
        BTreeSet::from([
            report.csv.asset_id,
            report.plot_svg.asset_id,
            report.plot_png.asset_id
        ])
    );
}

#[test]
fn happy_path_dsp_vector_sweep_emits_all_artifacts_and_dag() {
    let dir = TempDir::new("happy_dsp");
    let mut db = AssetDb::new();
    let spec = dsp_sweep_spec("dsp_fft_sweep");

    let report =
        run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db).expect("sweep bridge succeeds");

    assert_eq!(report.study_name, "dsp_fft_sweep");
    assert_eq!(report.param_name, "freq");
    assert_eq!(report.output_var, "spec");
    assert_eq!(report.residual_var.as_deref(), Some("res"));
    assert_eq!(report.reduction, OutputReduction::Max);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.stats.step_count, 5);
    assert!(report.convergence.passed);
    assert!(report.convergence.gci.is_none());

    // Peak single-sided FFT magnitude for an amplitude-2.0 integer-bin sine is 2.0.
    for step in &report.steps {
        assert_eq!(step.output_rows, 1);
        assert!(step.output_cols >= 64);
        assert!(
            (step.output_summary - 2.0).abs() < 1e-6,
            "expected peak FFT mag ~2.0, got {}",
            step.output_summary
        );
        assert!(step.residual.is_some_and(|r| r > 0.5 && r < 2.0));
    }

    let csv_text = fs::read_to_string(&report.csv.path).expect("read csv");
    let lines: Vec<&str> = csv_text.lines().collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(
        lines[0],
        "step_index,param_name,param_value,output_summary,output_rows,output_cols,output_min,output_max,output_mean,output_norm,residual"
    );

    assert!(report.plot_svg_text.starts_with("<svg "));
    assert!(report.plot_svg_text.contains("<polyline "));
    assert!(report.plot_svg_text.contains("width=\"640\""));
    assert!(report.plot_svg_text.contains("height=\"280\""));
    assert_eq!(
        sha256_hex(report.plot_svg_text.as_bytes()),
        report.plot_svg.sha256
    );

    let json = &report.report_json_text;
    assert!(json.contains(&format!("\"schema\": \"{SIM_MATRIX_SWEEP_SCHEMA}\"")));
    assert!(json.contains("\"study_name\": \"dsp_fft_sweep\""));
    assert!(json.contains("\"passed\": true"));
    assert!(json.contains(&report.csv.sha256));
    assert!(json.contains(&report.plot_svg.sha256));
    assert!(json.contains(&report.plot_png.sha256));

    assert_valid_png(&report, 640, 280);
    assert_asset_db_graph(&report, &db);
}

#[test]
fn deterministic_repeatability_is_byte_identical() {
    let dir_a = TempDir::new("det_a");
    let dir_b = TempDir::new("det_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let mut spec = dsp_sweep_spec("repeat_check");
    spec.plot_width = DEFAULT_PLOT_WIDTH;
    spec.plot_height = DEFAULT_PLOT_HEIGHT;
    spec.convergence = ConvergenceSpec {
        output_range: Some((1.5, 2.5)),
        max_rel_step_change: Some(1e-6),
        ..ConvergenceSpec::default()
    };

    let rep_a = run_sim_matrix_sweep_bridge(&spec, dir_a.path(), &mut db_a).expect("run a");
    let rep_b = run_sim_matrix_sweep_bridge(&spec, dir_b.path(), &mut db_b).expect("run b");
    assert!(rep_a.convergence.passed, "{:?}", rep_a.convergence);

    assert_eq!(rep_a.csv.sha256, rep_b.csv.sha256);
    assert_eq!(rep_a.plot_svg.sha256, rep_b.plot_svg.sha256);
    assert_eq!(rep_a.plot_png.sha256, rep_b.plot_png.sha256);
    assert_eq!(rep_a.report_json.sha256, rep_b.report_json.sha256);

    assert_eq!(
        fs::read(&rep_a.csv.path).unwrap(),
        fs::read(&rep_b.csv.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.plot_svg.path).unwrap(),
        fs::read(&rep_b.plot_svg.path).unwrap()
    );
    assert_eq!(
        fs::read(&rep_a.plot_png.path).unwrap(),
        fs::read(&rep_b.plot_png.path).unwrap()
    );
    assert_eq!(rep_a.report_json_text, rep_b.report_json_text);
}

#[test]
fn grid_convergence_index_pass_on_second_order_refinement() {
    let dir = TempDir::new("gci_pass");
    let mut db = AssetDb::new();
    let mut spec = SimMatrixSweepSpec::new(
        "gci_order2",
        "h",
        SweepRange::Explicit {
            values: vec![0.4, 0.2, 0.1, 0.05],
        },
        "err = 1.2 * h * h\ny = 2.5 + err\n",
        "y",
    );
    spec.residual_var = Some("err".to_string());
    spec.convergence = ConvergenceSpec {
        use_sweep_param_as_h: true,
        gci_safety_factor: 1.25,
        max_gci_fine: Some(0.01),
        min_order: Some(1.9),
        asymptotic_ratio_tol: Some(0.02),
        max_final_residual: Some(0.005),
        require_monotonic_residual: true,
        max_rel_step_change: Some(0.01),
        output_range: Some((2.49, 2.75)),
    };

    let report = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db).expect("gci sweep ok");
    assert!(report.convergence.passed, "{:?}", report.convergence);
    assert!(report.convergence.gci_error.is_none());

    let gci = report.convergence.gci.expect("gci report present");
    assert!((gci.order - 2.0).abs() < 1e-6, "order={}", gci.order);
    assert!(
        (gci.extrapolated - 2.5).abs() < 1e-6,
        "extrapolated={}",
        gci.extrapolated
    );
    assert!(
        (gci.asymptotic_ratio - 1.0).abs() < 0.01,
        "asymptotic_ratio={}",
        gci.asymptotic_ratio
    );
    assert!(report.report_json_text.contains("\"gci\": {"));
    assert!(report.report_json_text.contains("\"passed\": true"));
}

#[test]
fn convergence_checks_fail_on_oscillatory_non_refining_and_thresholds() {
    let dir = TempDir::new("conv_fail");
    let mut db = AssetDb::new();

    // 1. Oscillatory refinement study fails GCI computation.
    let mut osc = SimMatrixSweepSpec::new(
        "gci_oscillatory",
        "h",
        SweepRange::Explicit {
            values: vec![0.4, 0.2, 0.1],
        },
        "y = 2.0 + sin(h * 100.0) * 0.5\n",
        "y",
    );
    osc.convergence = ConvergenceSpec {
        use_sweep_param_as_h: true,
        max_gci_fine: Some(0.1),
        ..ConvergenceSpec::default()
    };
    let rep_osc = run_sim_matrix_sweep_bridge(&osc, dir.path(), &mut db).expect("osc executes");
    assert!(!rep_osc.convergence.passed);
    assert!(rep_osc.convergence.gci.is_none());
    assert!(rep_osc.convergence.gci_error.is_some());
    assert!(rep_osc.report_json_text.contains("\"passed\": false"));

    // 2. Non-refining (increasing) h fails GCI computation.
    let mut inc = SimMatrixSweepSpec::new(
        "gci_increasing_h",
        "h",
        SweepRange::Explicit {
            values: vec![0.1, 0.2, 0.4],
        },
        "y = 2.5 + h * h\n",
        "y",
    );
    inc.convergence = ConvergenceSpec {
        use_sweep_param_as_h: true,
        ..ConvergenceSpec::default()
    };
    let rep_inc = run_sim_matrix_sweep_bridge(&inc, dir.path(), &mut db).expect("inc executes");
    assert!(!rep_inc.convergence.passed);
    assert!(rep_inc.convergence.gci_error.is_some());

    // 3. Monotonic residual & tight threshold violations fail cleanly.
    let mut bad_trend = SimMatrixSweepSpec::new(
        "bad_trend",
        "k",
        SweepRange::Explicit {
            values: vec![1.0, 2.0, 3.0],
        },
        "y = k * k\nres = abs(k - 2.0) + 0.1\n",
        "y",
    );
    bad_trend.residual_var = Some("res".to_string());
    bad_trend.convergence = ConvergenceSpec {
        require_monotonic_residual: true,
        max_final_residual: Some(0.05),
        max_rel_step_change: Some(0.01),
        output_range: Some((0.0, 5.0)),
        max_gci_fine: Some(0.01),
        ..ConvergenceSpec::default()
    };
    let rep_bad =
        run_sim_matrix_sweep_bridge(&bad_trend, dir.path(), &mut db).expect("bad trend executes");
    assert!(!rep_bad.convergence.passed);
    for expected in [
        "monotonic_residual",
        "max_final_residual",
        "max_rel_step_change",
        "output_range",
        "max_gci_fine",
    ] {
        assert!(
            rep_bad
                .convergence
                .checks
                .iter()
                .any(|c| c.name == expected && !c.passed),
            "expected check '{expected}' to fail: {:?}",
            rep_bad.convergence.checks
        );
    }
}

#[test]
fn output_reductions_match_expected_vector_values() {
    let dir = TempDir::new("reductions");
    let mut db = AssetDb::new();
    let cases = [
        (OutputReduction::First, 3.0),
        (OutputReduction::Last, 4.0),
        (OutputReduction::Mean, 3.5),
        (OutputReduction::Min, 3.0),
        (OutputReduction::Max, 4.0),
        (OutputReduction::Norm, 5.0),
        (OutputReduction::Sum, 7.0),
    ];

    for (reduction, expected) in cases {
        let mut spec = SimMatrixSweepSpec::new(
            format!("red_{}", reduction.as_str()),
            "scale",
            SweepRange::Explicit {
                values: vec![1.0, 2.0],
            },
            "v = [3.0 * scale, 4.0 * scale]\n",
            "v",
        );
        spec.reduction = reduction;
        let rep = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db).expect("reduction ok");
        assert!((rep.steps[0].output_summary - expected).abs() < 1e-12);
        assert!((rep.steps[1].output_summary - 2.0 * expected).abs() < 1e-12);
    }
}

#[test]
fn rejects_invalid_study_names_and_path_traversal() {
    let bad_names = [
        "",
        ".hidden",
        "trailing.",
        "a..b",
        "../escape",
        "sub/dir",
        "sub\\dir",
        "C:bad",
        "/abs",
        "has space",
        "bad\0name",
        "bad\nname",
        "CON",
        "nul.txt",
        "COM1",
        "lpt9",
    ];
    for name in bad_names {
        assert!(
            matches!(
                validate_study_name(name),
                Err(SimMatrixSweepError::InvalidStudyName(_))
            ),
            "expected invalid study name error for {name:?}"
        );
    }
    let too_long = "a".repeat(MAX_STUDY_NAME_LEN + 1);
    assert!(matches!(
        validate_study_name(&too_long),
        Err(SimMatrixSweepError::InvalidStudyName(_))
    ));

    let mut db = AssetDb::new();
    let spec = dsp_sweep_spec("valid_name");
    for bad_dir in [
        Path::new(""),
        Path::new("relative/../escape"),
        Path::new("bad\0dir"),
        Path::new("bad\ndir"),
    ] {
        let err = run_sim_matrix_sweep_bridge(&spec, bad_dir, &mut db).expect_err("must reject");
        assert!(
            matches!(err, SimMatrixSweepError::InvalidOutputPath(_)),
            "expected InvalidOutputPath for {bad_dir:?}, got {err:?}"
        );
    }
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn rejects_invalid_output_targets_and_rolls_back_atomically() {
    // Cross-platform: pre-existing directory where a target artifact file would be written.
    let dir = TempDir::new("rollback_dir");
    let mut db = AssetDb::new();
    let spec = dsp_sweep_spec("dir_collision");
    fs::create_dir_all(dir.path().join("dir_collision.plot.png")).expect("create blocking dir");

    let err = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db)
        .expect_err("directory at png target must fail");
    assert!(matches!(err, SimMatrixSweepError::InvalidOutputPath(_)));
    assert!(!dir.path().join("dir_collision.sweep.csv").exists());
    assert!(!dir.path().join("dir_collision.plot.svg").exists());
    assert!(!dir.path().join("dir_collision.report.json").exists());
    assert_eq!(db.asset_count(), 0);

    // Existing regular file passed as out_dir must fail.
    let file_as_dir = dir.path().join("not_a_dir");
    fs::write(&file_as_dir, b"x").expect("write file");
    let err2 = run_sim_matrix_sweep_bridge(&spec, &file_as_dir, &mut db)
        .expect_err("file as out_dir must fail");
    assert!(matches!(err2, SimMatrixSweepError::InvalidOutputPath(_)));
    assert_eq!(db.asset_count(), 0);
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_for_out_dir_and_artifact_targets() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new("symlink_guard");
    let real_dir = root.path().join("real");
    fs::create_dir_all(&real_dir).expect("create real dir");
    let link_dir = root.path().join("link");
    symlink(&real_dir, &link_dir).expect("create dir symlink");

    let mut db = AssetDb::new();
    let spec = dsp_sweep_spec("symlink_study");

    // Symlinked output directory must be rejected.
    let err = run_sim_matrix_sweep_bridge(&spec, &link_dir, &mut db)
        .expect_err("symlink out_dir must fail");
    assert!(matches!(err, SimMatrixSweepError::InvalidOutputPath(_)));
    assert_eq!(fs::read_dir(&real_dir).expect("read real dir").count(), 0);
    assert_eq!(db.asset_count(), 0);

    // Pre-planted symlink at one artifact path must fail and leave zero partial artifacts.
    let victim = root.path().join("victim.json");
    fs::write(&victim, b"keep").expect("write victim");
    let symlink_target = real_dir.join("symlink_study.report.json");
    symlink(&victim, &symlink_target).expect("create artifact symlink");

    let err2 = run_sim_matrix_sweep_bridge(&spec, &real_dir, &mut db)
        .expect_err("symlink artifact target must fail");
    assert!(matches!(err2, SimMatrixSweepError::InvalidOutputPath(_)));
    assert!(!real_dir.join("symlink_study.sweep.csv").exists());
    assert!(!real_dir.join("symlink_study.plot.svg").exists());
    assert!(!real_dir.join("symlink_study.plot.png").exists());
    assert_eq!(fs::read(&victim).expect("read victim"), b"keep");
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn rejects_invalid_parameters_scripts_and_non_finite_outputs() {
    let dir = TempDir::new("invalid_cases");
    let mut db = AssetDb::new();

    // Invalid sweep step bounds and non-finite sweep values.
    let bad_sweeps = [
        SweepRange::Linspace {
            start: 0.0,
            end: 1.0,
            steps: 1,
        },
        SweepRange::Linspace {
            start: 0.0,
            end: 1.0,
            steps: MAX_SWEEP_STEPS + 1,
        },
        SweepRange::Linspace {
            start: 2.0,
            end: 2.0,
            steps: 3,
        },
        SweepRange::Linspace {
            start: f64::NAN,
            end: 1.0,
            steps: 3,
        },
        SweepRange::Linspace {
            start: 0.0,
            end: f64::INFINITY,
            steps: 3,
        },
        SweepRange::Explicit {
            values: vec![1.0],
        },
        SweepRange::Explicit {
            values: vec![1.0, f64::NAN],
        },
        SweepRange::Explicit {
            values: vec![1.0, f64::NEG_INFINITY],
        },
    ];
    for sweep in bad_sweeps {
        let spec = SimMatrixSweepSpec::new("bad_sweep", "x", sweep, "y = x * 2", "y");
        let err = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db).expect_err("must fail");
        assert!(
            matches!(err, SimMatrixSweepError::InvalidParameter(_)),
            "got {err:?}"
        );
    }

    // Invalid identifiers & builtins.
    for bad_ident in ["", "1abc", "sin", "mean", "pi", "bad-name"] {
        let spec = SimMatrixSweepSpec::new(
            "bad_ident",
            bad_ident,
            SweepRange::Explicit {
                values: vec![1.0, 2.0],
            },
            "y = 1",
            "y",
        );
        assert!(matches!(
            run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db),
            Err(SimMatrixSweepError::InvalidParameter(_))
        ));
    }

    // Too many fixed params and non-finite fixed param.
    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_FIXED_PARAMS {
        too_many.insert(format!("p{i}"), i as f64);
    }
    let mut spec_many = dsp_sweep_spec("too_many_fixed");
    spec_many.fixed_params = too_many;
    assert!(matches!(
        run_sim_matrix_sweep_bridge(&spec_many, dir.path(), &mut db),
        Err(SimMatrixSweepError::InvalidParameter(_))
    ));

    let mut spec_nan_fixed = dsp_sweep_spec("nan_fixed");
    spec_nan_fixed
        .fixed_params
        .insert("fs".to_string(), f64::NAN);
    assert!(matches!(
        run_sim_matrix_sweep_bridge(&spec_nan_fixed, dir.path(), &mut db),
        Err(SimMatrixSweepError::InvalidParameter(_))
    ));

    // Duplicate fixed param colliding with sweep param_name.
    let mut spec_dup = dsp_sweep_spec("dup_fixed");
    spec_dup.fixed_params.insert("freq".to_string(), 10.0);
    assert!(matches!(
        run_sim_matrix_sweep_bridge(&spec_dup, dir.path(), &mut db),
        Err(SimMatrixSweepError::InvalidParameter(_))
    ));

    // Plot dimensions out of bounds.
    let mut spec_plot = dsp_sweep_spec("bad_plot_dim");
    spec_plot.plot_width = MIN_PLOT_DIM - 1;
    assert!(matches!(
        run_sim_matrix_sweep_bridge(&spec_plot, dir.path(), &mut db),
        Err(SimMatrixSweepError::InvalidParameter(_))
    ));

    // Invalid scripts.
    let oversized = "y = 1\n".repeat(MAX_SCRIPT_BYTES / 5 + 2);
    for bad_script in ["", "   \n# only comment\n", "y = 1\0", oversized.as_str()] {
        let spec = SimMatrixSweepSpec::new(
            "bad_script",
            "x",
            SweepRange::Explicit {
                values: vec![1.0, 2.0],
            },
            bad_script,
            "y",
        );
        assert!(matches!(
            run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db),
            Err(SimMatrixSweepError::InvalidScript(_))
        ));
    }

    // Syntax error / missing output var / division by zero / overflow to Inf.
    let eval_cases = [
        "y = (1 + 2",
        "z = x * 2",
        "y = 1.0 / (x - 1.0)",
        "y = exp(1000.0 * x)",
    ];
    for script in eval_cases {
        let spec = SimMatrixSweepSpec::new(
            "eval_fail",
            "x",
            SweepRange::Explicit {
                values: vec![1.0, 2.0],
            },
            script,
            "y",
        );
        let err = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db).expect_err("must fail");
        assert!(
            matches!(
                err,
                SimMatrixSweepError::Eval(_) | SimMatrixSweepError::NonFiniteOutput(_)
            ),
            "unexpected error for {script:?}: {err:?}"
        );
    }

    // Zero artifacts written and empty AssetDb after all rejections.
    assert_eq!(fs::read_dir(dir.path()).expect("read dir").count(), 0);
    assert_eq!(db.asset_count(), 0);
}

#[test]
fn rollback_preserves_existing_asset_ids_external_edges_and_payloads_on_cycle() {
    let dir = TempDir::new("rollback_cycle");
    let mut db = AssetDb::new();
    let spec = dsp_sweep_spec("cycle_study");
    let prefix = study_uri_prefix(&spec.study_name);

    let csv_uri = format!("{prefix}/sweep.csv");
    let svg_uri = format!("{prefix}/plot.svg");
    let png_uri = format!("{prefix}/plot.png");
    let json_uri = format!("{prefix}/report.json");

    let csv_payload = b"old,csv\n1,2\n".to_vec();
    let svg_payload = b"<svg>old</svg>".to_vec();
    let png_payload = b"old-png-bytes".to_vec();
    let json_payload = br#"{"old":true}"#.to_vec();

    let mut csv_meta = BTreeMap::new();
    csv_meta.insert("origin".to_string(), "preexisting_csv".to_string());
    let mut svg_meta = BTreeMap::new();
    svg_meta.insert("origin".to_string(), "preexisting_svg".to_string());
    let mut png_meta = BTreeMap::new();
    png_meta.insert("origin".to_string(), "preexisting_png".to_string());
    let mut json_meta = BTreeMap::new();
    json_meta.insert("origin".to_string(), "preexisting_json".to_string());

    let csv_id = db.upsert(
        csv_uri.clone(),
        AssetKind::Generic,
        csv_payload.clone(),
        csv_meta.clone(),
    );
    let svg_id = db.upsert(
        svg_uri.clone(),
        AssetKind::Generic,
        svg_payload.clone(),
        svg_meta.clone(),
    );
    let png_id = db.upsert(
        png_uri.clone(),
        AssetKind::Texture,
        png_payload.clone(),
        png_meta.clone(),
    );
    let json_id = db.upsert(
        json_uri.clone(),
        AssetKind::Generic,
        json_payload.clone(),
        json_meta.clone(),
    );

    let csv_prov = ProvenanceRecord::new(
        "test-tool",
        "1.0",
        "seed-csv",
        vec![sha256_hex(b"parent")],
        BTreeMap::from([("keep".to_string(), "yes".to_string())]),
    );
    db.set_provenance(csv_id, csv_prov.clone())
        .expect("set provenance");

    let ext_id = db.upsert(
        "sim://external/consumer",
        AssetKind::Generic,
        b"external".to_vec(),
        BTreeMap::new(),
    );
    // External edge into csv, plus a reverse edge that triggers CycleDetected
    // on json -> csv after earlier edges (svg->csv, png->svg, png->csv) were added.
    db.add_dependency(ext_id, csv_id)
        .expect("add external edge");
    db.add_dependency(csv_id, json_id)
        .expect("add reverse edge");

    let err = run_sim_matrix_sweep_bridge(&spec, dir.path(), &mut db)
        .expect_err("reverse edge must trigger CycleDetected");
    assert!(
        matches!(err, SimMatrixSweepError::AssetDb(ref msg) if msg.contains("CycleDetected") || msg.to_lowercase().contains("cycle")),
        "expected CycleDetected error, got {err:?}"
    );

    // Existing AssetIds, kinds, payloads, metadata, and provenance must be preserved.
    let csv_after = db.get_by_uri(&csv_uri).expect("csv still registered");
    assert_eq!(csv_after.id, csv_id);
    assert_eq!(csv_after.kind, AssetKind::Generic);
    assert_eq!(csv_after.payload.as_slice(), csv_payload.as_slice());
    assert_eq!(csv_after.metadata, csv_meta);
    assert_eq!(db.provenance(csv_id), Some(&csv_prov));

    let svg_after = db.get_by_uri(&svg_uri).expect("svg still registered");
    assert_eq!(svg_after.id, svg_id);
    assert_eq!(svg_after.kind, AssetKind::Generic);
    assert_eq!(svg_after.payload.as_slice(), svg_payload.as_slice());
    assert_eq!(svg_after.metadata, svg_meta);

    let png_after = db.get_by_uri(&png_uri).expect("png still registered");
    assert_eq!(png_after.id, png_id);
    assert_eq!(png_after.kind, AssetKind::Texture);
    assert_eq!(png_after.payload.as_slice(), png_payload.as_slice());
    assert_eq!(png_after.metadata, png_meta);

    let json_after = db.get_by_uri(&json_uri).expect("json still registered");
    assert_eq!(json_after.id, json_id);
    assert_eq!(json_after.kind, AssetKind::Generic);
    assert_eq!(json_after.payload.as_slice(), json_payload.as_slice());
    assert_eq!(json_after.metadata, json_meta);

    // External edge and pre-existing reverse edge must be preserved; newly added edges rolled back.
    assert_eq!(db.dependencies(ext_id), vec![csv_id]);
    assert_eq!(db.dependencies(csv_id), vec![json_id]);
    assert_eq!(db.dependents(csv_id), vec![ext_id]);
    assert!(db.dependencies(svg_id).is_empty());
    assert!(db.dependencies(png_id).is_empty());
    assert!(db.dependencies(json_id).is_empty());
    assert_eq!(db.asset_count(), 5);
    assert_eq!(fs::read_dir(dir.path()).expect("read dir").count(), 0);
}
