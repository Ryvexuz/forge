mod support;

use std::fs;
use std::path::PathBuf;

use rigid_body::settings::{
    Rigid31Settings, RootLayout, create_exclusive_artifact_file, discover_broadsword_root,
    parse_strict_f64, parse_strict_toml, validate_relative_path,
};
use rigid_body::{PhysicsError, Quat, Vec3};

use support::reference::{verify_convex_ref_rationally, verify_dynamics_ref_analytically};
use support::stability::{
    RestTraceSpec, StabilityFailure, judge_trace_stream, obb_obb_penetration,
};
use support::{
    REQUIRED_FIXTURES, count_actual_cases, load_crate_settings, load_verified_fixture_bytes,
    parse_provenance_table, parse_sectioned_fixture, sha256_hex,
};

#[test]
fn acceptance_inventory_is_complete() {
    let (crate_root, settings) = load_crate_settings();

    // Verify root discovery (Standalone under forge.toml, or Projects/Worktrees under harness)
    let discovered = discover_broadsword_root(
        &crate_root,
        settings.rigid31_max_root_search_levels,
        &settings.rigid31_artifact_subdir,
    )
    .expect("discover_broadsword_root failed for rigid-body crate");
    assert!(
        matches!(
            discovered.layout,
            RootLayout::Standalone | RootLayout::Worktrees | RootLayout::Projects
        ),
        "unexpected root layout"
    );

    // Verify synthetic Projects & Worktrees root discovery in scratch/ (nearest root selection)
    let tmp_tag = format!("n31-m1-root-check-{}", std::process::id());
    let synth_base = discovered.scratch_dir.join(&tmp_tag);
    if synth_base.exists() {
        let _ = fs::remove_dir_all(&synth_base);
    }
    let _cleanup = TempDirGuard(synth_base.clone());

    for (layout_dir, expected_layout) in [
        ("projects", RootLayout::Projects),
        ("worktrees", RootLayout::Worktrees),
    ] {
        let root_dir = synth_base.join(layout_dir);
        let crate_sub = root_dir.join(layout_dir).join("rigid-body");
        fs::create_dir_all(&crate_sub).unwrap();
        let root_toml =
            "root = \".\"\r\nscratch_dir = \"scratch\"\r\nprojects_dir = \"projects\"\r\nworktrees_dir = \"worktrees\"\r\n";
        fs::write(root_dir.join("forge.toml"), root_toml).unwrap();
        let found = discover_broadsword_root(
            &crate_sub,
            settings.rigid31_max_root_search_levels,
            &settings.rigid31_artifact_subdir,
        )
        .expect("synthetic root discovery failed");
        assert_eq!(found.layout, expected_layout);
        assert_eq!(
            found.artifact_dir,
            found.scratch_dir.join(&settings.rigid31_artifact_subdir)
        );
    }

    // Verify exclusive artifact creation under scratch/ refuses overwrite
    let excl_rel = format!("{tmp_tag}/exclusive_probe.txt");
    let (_, mut f) = create_exclusive_artifact_file(&discovered.scratch_dir, &excl_rel)
        .expect("exclusive artifact creation failed");
    use std::io::Write;
    writeln!(f, "probe").unwrap();
    drop(f);
    assert!(
        create_exclusive_artifact_file(&discovered.scratch_dir, &excl_rel).is_err(),
        "second create_exclusive_artifact_file must refuse overwrite"
    );

    // Verify provenance table & all 8 fixtures
    let provenance = parse_provenance_table(&crate_root).expect("failed to parse PROVENANCE.md");
    assert_eq!(
        provenance.len(),
        REQUIRED_FIXTURES.len(),
        "PROVENANCE.md must cover all 8 fixtures"
    );

    let mut total_cases = 0usize;
    for file_name in REQUIRED_FIXTURES {
        let prov = provenance
            .iter()
            .find(|p| p.file == file_name)
            .unwrap_or_else(|| panic!("missing provenance entry for {file_name}"));

        let bytes = load_verified_fixture_bytes(&crate_root, &settings, file_name)
            .unwrap_or_else(|e| panic!("failed to load {file_name}: {e}"));
        let actual_sha = sha256_hex(&bytes);
        assert_eq!(
            bytes.len(),
            prov.bytes,
            "byte size mismatch for {file_name}"
        );
        assert_eq!(
            actual_sha, prov.sha256,
            "SHA-256 mismatch for {file_name}"
        );

        let text = std::str::from_utf8(&bytes).expect("fixture must be UTF-8");
        let parsed = parse_sectioned_fixture(text, settings.rigid31_max_bodies)
            .unwrap_or_else(|e| panic!("failed to parse {file_name}: {e}"));
        assert_eq!(parsed.schema, 1, "{file_name} schema must be 1");
        assert!(!parsed.units.is_empty(), "{file_name} units must be non-empty");
        assert!(parsed.header.contains_key("schema"));
        assert_eq!(parsed.schema, prov.schema);
        assert_eq!(parsed.provenance_id, prov.provenance_id);

        let actual_cases = count_actual_cases(file_name, &parsed);
        assert!(actual_cases > 0, "{file_name} actual cases must be > 0");
        assert_eq!(
            parsed.declared_cases, actual_cases,
            "{file_name} declared_cases != actual_cases"
        );
        assert_eq!(parsed.declared_cases, prov.cases);
        total_cases += actual_cases;

        if file_name == "convex.ref" {
            let n_rat = verify_convex_ref_rationally(
                &parsed,
                settings.rigid31_numeric_absolute_tolerance,
                settings.rigid31_numeric_relative_tolerance,
            )
            .expect("convex.ref failed independent rational verification");
            assert_eq!(n_rat, parsed.declared_cases);
        } else if file_name == "dynamics.ref" {
            let n_dyn = verify_dynamics_ref_analytically(
                &parsed,
                settings.rigid31_numeric_absolute_tolerance,
                settings.rigid31_numeric_relative_tolerance,
            )
            .expect("dynamics.ref failed independent analytic verification");
            assert_eq!(n_dyn, parsed.declared_cases);
        }

        // Mutated fixture byte check: changing 1 byte breaks SHA-256 provenance
        let mut mutated = bytes.clone();
        mutated[0] ^= 0x01;
        assert_ne!(sha256_hex(&mutated), prov.sha256);
    }

    // Hostile settings & parser rejections (missing key, unknown key, duplicate, CR, signs, non-finite, paths)
    let raw_toml =
        fs::read_to_string(crate_root.join("broadsword.toml")).expect("read broadsword.toml");
    let dup_toml = format!("{raw_toml}rigid31_box_count = 1000\n");
    assert!(matches!(
        Rigid31Settings::parse_toml(&dup_toml),
        Err(PhysicsError::DuplicateKey { .. })
    ));

    let crlf_toml = raw_toml.replace('\n', "\r\n");
    assert!(matches!(
        Rigid31Settings::parse_toml(&crlf_toml),
        Err(PhysicsError::MalformedSyntax { .. })
    ));

    let missing_toml: String = raw_toml
        .lines()
        .filter(|l| !l.starts_with("rigid31_inertia_min"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(matches!(
        Rigid31Settings::parse_toml(&missing_toml),
        Err(PhysicsError::MissingSetting { .. })
    ));

    let unknown_toml = format!("{raw_toml}rigid31_extra_unknown = 1\n");
    assert!(matches!(
        Rigid31Settings::parse_toml(&unknown_toml),
        Err(PhysicsError::UnknownSetting { .. })
    ));

    assert!(matches!(
        parse_strict_toml("a = ++1\n"),
        Err(PhysicsError::MalformedSyntax { .. })
    ));
    assert!(matches!(
        parse_strict_f64("NaN", "test"),
        Err(PhysicsError::NonFinite { .. })
    ));
    assert!(matches!(
        parse_strict_f64("1e-320", "test"),
        Err(PhysicsError::OutOfBand { .. })
    ));
    assert!(matches!(
        validate_relative_path("a\\b"),
        Err(PhysicsError::UnsafePath { .. })
    ));
    assert!(matches!(
        validate_relative_path("../escape"),
        Err(PhysicsError::UnsafePath { .. })
    ));

    println!(
        "r11 acceptance_inventory_is_complete: settings=41 fixtures={} total_cases={} layout={:?}",
        REQUIRED_FIXTURES.len(),
        total_cases,
        discovered.layout
    );
}

#[test]
fn stability_judge_rejects_corruption() {
    let (crate_root, settings) = load_crate_settings();
    let trace_bytes = load_verified_fixture_bytes(&crate_root, &settings, "rest.trace")
        .expect("load rest.trace");
    let trace_text = std::str::from_utf8(&trace_bytes).unwrap();
    let rest = RestTraceSpec::from_fixture_text(trace_text, &settings)
        .expect("parse rest.trace");
    let default_spec = support::stability::StabilitySpec::from_settings(&settings);
    assert_eq!(rest.spec.box_count, default_spec.box_count);

    // Positive resting trace across all 2400 settle + 4800 observe steps
    let pos_report = judge_trace_stream(rest.iter_frames(), &rest.spec)
        .expect("analytic resting trace must pass stability judge");
    assert_eq!(pos_report.steps_checked, 7200);
    assert_eq!(pos_report.observe_steps_checked, 4800);
    assert_eq!(pos_report.max_penetration, 0.0);
    assert_eq!(pos_report.max_drift, 0.0);
    assert_eq!(pos_report.max_linear_speed, 0.0);
    assert_eq!(pos_report.max_angular_speed, 0.0);

    // 1. Collapse (centre drift > 0.05) during observation
    let collapse_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 2500 {
                f.bodies[500].pos.y -= 0.2;
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("collapse must fail");
    assert!(matches!(
        collapse_err,
        StabilityFailure::ExcessDrift { step: 2500, .. }
    ));

    // 2. Excess penetration (> 0.01) while drift <= 0.05
    let pen_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 2500 {
                f.bodies[1].pos.y -= 0.02;
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("excess penetration must fail");
    assert!(matches!(
        pen_err,
        StabilityFailure::ExcessPenetration { step: 2500, .. }
    ));

    // Also verify independent rotated OBB-OBB SAT catches rotated overlap
    let rot_depth = obb_obb_penetration(
        Vec3::ZERO,
        Quat::IDENTITY,
        Vec3::splat(1.0),
        Vec3::new(2.115, 0.0, 0.0),
        Quat::new(0.8, 0.0, 0.0, 0.6),
        Vec3::splat(1.0),
    );
    assert!((rot_depth - 0.125).abs() < 1e-12);

    // 3. Excess linear & angular speed (> 0.01)
    let lin_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 2500 {
                f.bodies[10].lin_vel.x = 0.02;
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("excess linear speed must fail");
    assert!(matches!(
        lin_err,
        StabilityFailure::ExcessSpeed { step: 2500, .. }
    ));

    let ang_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 2500 {
                f.bodies[10].ang_vel.z = 0.02;
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("excess angular speed must fail");
    assert!(matches!(
        ang_err,
        StabilityFailure::ExcessSpeed { step: 2500, .. }
    ));

    // 4. NaN injection
    let nan_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 100 {
                f.bodies[0].pos.y = f64::NAN;
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("NaN must fail");
    assert!(matches!(
        nan_err,
        StabilityFailure::NonFinite { step: 100, .. }
    ));

    // 5. Missing body
    let missing_body_err = judge_trace_stream(
        rest.iter_frames().map(|mut f| {
            if f.step == 100 {
                f.bodies.pop();
            }
            f
        }),
        &rest.spec,
    )
    .expect_err("missing body must fail");
    assert!(matches!(
        missing_body_err,
        StabilityFailure::MissingBody {
            step: 100,
            expected: 1000,
            actual: 999
        }
    ));

    // 6. Empty and truncated traces
    let empty_err =
        judge_trace_stream(std::iter::empty(), &rest.spec).expect_err("empty trace must fail");
    assert!(matches!(empty_err, StabilityFailure::EmptyTrace));

    let trunc_err = judge_trace_stream(rest.iter_frames().take(2399), &rest.spec)
        .expect_err("truncated trace must fail");
    assert!(matches!(
        trunc_err,
        StabilityFailure::TruncatedTrace {
            expected_steps: 7200,
            actual_steps: 2399
        }
    ));

    // 7. Missing observation step
    let skip_err = judge_trace_stream(rest.iter_frames().filter(|f| f.step != 3000), &rest.spec)
        .expect_err("skipped observation step must fail");
    assert!(matches!(
        skip_err,
        StabilityFailure::MissingStep {
            expected: 3000,
            got: 3001
        }
    ));

    println!(
        "r3 stability_judge_rejects_corruption: positive_steps={} observe_steps={} rejections=7/7",
        pos_report.steps_checked, pos_report.observe_steps_checked
    );
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
