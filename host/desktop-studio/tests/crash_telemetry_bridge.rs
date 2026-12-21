//! IW7-E: crash-sim <-> game telemetry and deterministic replay bridge.
//!
//! Runs a real `crash_sim_core` barrier crash, checks the pulse, injury and energy metrics,
//! proves bit-exact replay, and checks the published CSV / PNG / JSON artifacts and their
//! `AssetDb` records, plus the fail-closed refusals.

// The bridge is loaded standalone until IW7-wire registers it in `lib.rs`; items the
// tests do not touch would otherwise be reported as dead code of this test crate.
#[allow(dead_code)]
#[path = "../src/crash_telemetry_bridge.rs"]
mod crash_telemetry_bridge;

use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use crash_sim_core::injury;
use crash_telemetry_bridge::{
    CrashTelemetryError, CrashTelemetryReport, CrashTelemetrySpec, PLOT_FILE, PLOT_HEIGHT,
    PLOT_WIDTH, REPORT_FILE, REPORT_SCHEMA, STANDARD_G, TELEMETRY_CSV_HEADER, TELEMETRY_FILE,
    bridge_uri_prefix, run_crash_telemetry_bridge,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png_raw;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw7e-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A short (100 ms) run so the suite stays fast.
fn quick(name: &str, speed: f64) -> CrashTelemetrySpec {
    let mut spec = CrashTelemetrySpec::frontal(name);
    spec.initial_speed_mps = speed;
    spec.dt = 5.0e-4;
    spec.steps = 300;
    spec
}

fn run_ok(spec: &CrashTelemetrySpec, out: &Path, db: &mut AssetDb) -> CrashTelemetryReport {
    run_crash_telemetry_bridge(spec, out, db).unwrap_or_else(|e| panic!("bridge failed: {e}"))
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn frontal_crash_publishes_consistent_telemetry_report_and_plot() {
    let out = scratch("happy");
    let mut db = AssetDb::new();
    let spec = CrashTelemetrySpec::frontal("frontal_54kmh");
    let r = run_ok(&spec, &out, &mut db);

    // Simulation shape.
    assert_eq!(r.node_count, 12);
    assert_eq!(r.beam_count, 42);
    assert_eq!(r.sample_count, spec.steps + 1);
    assert!(r.substeps >= 4);

    // Pulse: contact near gap / v0, a real deceleration, rebound bounded by the damping.
    let p = &r.pulse;
    let contact = p.first_contact_s.expect("barrier contact");
    let expect_contact = spec.barrier_gap_m / spec.initial_speed_mps;
    assert!(
        (contact - expect_contact).abs() < 2.0 * spec.dt,
        "contact {contact}"
    );
    assert!(p.peak_g > 10.0 && p.peak_g < 80.0, "peak {} g", p.peak_g);
    assert!(
        p.raw_peak_g >= p.peak_g * 0.9,
        "raw {} vs cfc {}",
        p.raw_peak_g,
        p.peak_g
    );
    assert!(p.peak_time_s > contact && p.peak_time_s < 0.15);
    assert!(
        p.final_speed_mps < 0.0,
        "vehicle rebounds: {}",
        p.final_speed_mps
    );
    assert!(
        p.restitution > 0.0 && p.restitution < 1.0,
        "e = {}",
        p.restitution
    );
    assert!((p.measured_delta_v_mps - spec.initial_speed_mps * (1.0 + p.restitution)).abs() < 1e-9);
    assert!(
        (p.delta_v_mps - p.measured_delta_v_mps).abs() < 0.05 * p.measured_delta_v_mps,
        "integral dv {} vs measured {}",
        p.delta_v_mps,
        p.measured_delta_v_mps
    );
    assert!(
        p.max_crush_m > 0.2 && p.max_crush_m < 0.6,
        "crush {}",
        p.max_crush_m
    );
    let dur = p.pulse_duration_s.expect("pulse duration");
    assert!(dur > 0.03 && dur < 0.2, "duration {dur}");
    assert!(p.olc_mps2.is_some_and(|o| o > 0.0 && o.is_finite()));

    // Injury metrics are finite and ordered (HIC36 window contains HIC15's candidates).
    let i = &r.injury;
    assert!(i.hic15 > 0.0 && i.hic15.is_finite());
    assert!(i.hic36 >= i.hic15, "hic36 {} < hic15 {}", i.hic36, i.hic15);
    assert!(i.hic15_window_s.1 - i.hic15_window_s.0 <= 0.015 + 1e-12);
    assert!(i.clip_3ms_g > 0.0 && i.clip_3ms_g <= p.peak_g + 1e-9);
    assert!(i.asi > 0.0 && i.asi.is_finite());
    assert!(["A", "B", "C", "exceeds"].contains(&i.asi_class));

    // Energy: starts as pure kinetic energy, never grows, and damping/contact dissipate.
    let e = &r.energy;
    let ke0 = 0.5 * spec.vehicle_mass_kg * spec.initial_speed_mps.powi(2);
    assert!((e.initial_kinetic_j - ke0).abs() < 1e-6 * ke0);
    assert!(
        e.max_energy_growth_rel <= 0.02,
        "growth {}",
        e.max_energy_growth_rel
    );
    assert!(e.dissipated_j > 0.0 && e.dissipated_j < ke0);
    assert!(
        e.peak_elastic_j > 0.1 * ke0,
        "crush stores energy: {}",
        e.peak_elastic_j
    );
    let closes = e.final_kinetic_j + e.final_elastic_j + e.dissipated_j;
    assert!((closes - e.initial_kinetic_j).abs() < 1e-6 * ke0);

    // Replay.
    assert!(r.replay.bit_exact);
    assert_eq!(r.replay.run_a_hash, r.replay.run_b_hash);
    assert_eq!(r.replay.samples_compared, r.sample_count);

    // Artifacts on disk match the report and the database.
    let job = out.join("frontal_54kmh");
    assert_eq!(r.job_dir, job);
    assert_eq!(
        dir_listing(&job),
        vec![REPORT_FILE, PLOT_FILE, TELEMETRY_FILE]
    );
    assert_eq!(
        dir_listing(&out),
        vec!["frontal_54kmh"],
        "no staging leftovers"
    );
    assert_eq!(r.artifacts.len(), 3);
    assert_eq!(db.asset_count(), 3);
    let prefix = bridge_uri_prefix("frontal_54kmh");
    for a in &r.artifacts {
        let bytes = read(&a.path);
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        assert_eq!(a.uri, format!("{prefix}/{}", a.file));
        let rec = db.get_by_uri(&a.uri).expect("published");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(
            rec.metadata.get("replay_hash"),
            Some(&format!("{:016x}", r.replay.run_a_hash))
        );
    }
    let telemetry = r.artifact("telemetry").unwrap();
    let plot = r.artifact("pulse_plot").unwrap();
    let report = r.artifact("crash_report").unwrap();
    assert_eq!(plot.kind, AssetKind::Texture);
    assert_eq!(telemetry.kind, AssetKind::Generic);
    assert_eq!(db.dependencies(plot.asset_id), vec![telemetry.asset_id]);
    let mut report_deps = db.dependencies(report.asset_id);
    report_deps.sort();
    let mut expect_deps = vec![telemetry.asset_id, plot.asset_id];
    expect_deps.sort();
    assert_eq!(report_deps, expect_deps);
    assert!(db.dependencies(telemetry.asset_id).is_empty());

    // CSV: header, one row per sample, monotone time, last hash = replay hash.
    let csv = String::from_utf8(read(&telemetry.path)).unwrap();
    assert_eq!(csv, r.telemetry_csv);
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some(TELEMETRY_CSV_HEADER));
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    assert_eq!(rows.len(), r.sample_count);
    let cols = TELEMETRY_CSV_HEADER.split(',').count();
    assert!(rows.iter().all(|row| row.len() == cols));
    let mut prev_t = -1.0;
    for (k, row) in rows.iter().enumerate() {
        assert_eq!(row[0].parse::<usize>().unwrap(), k);
        let t: f64 = row[1].parse().unwrap();
        assert!(t > prev_t);
        prev_t = t;
        for v in &row[1..cols - 1] {
            assert!(v.parse::<f64>().unwrap().is_finite(), "row {k}: {v}");
        }
    }
    assert_eq!(
        rows.last().unwrap()[cols - 1],
        format!("{:016x}", r.replay.run_a_hash)
    );
    let min_cfc_g = rows
        .iter()
        .map(|row| row[6].parse::<f64>().unwrap())
        .fold(f64::INFINITY, f64::min);
    assert!(
        (min_cfc_g + p.peak_g).abs() < 1e-5,
        "csv peak {min_cfc_g} vs {}",
        p.peak_g
    );

    // PNG decodes at the documented size and is not blank.
    let png = read(&plot.path);
    let decoded = decode_png_raw(&png, &DecodeLimits::standard_4k()).expect("png decodes");
    assert_eq!((decoded.width, decoded.height), (PLOT_WIDTH, PLOT_HEIGHT));
    let px = &decoded.data;
    let distinct: std::collections::BTreeSet<&[u8]> = px.chunks(4).collect();
    assert!(distinct.len() >= 4, "plot has curves, grid and background");

    // JSON report: schema, artifact digests, replay and metric echo.
    let json = String::from_utf8(read(&report.path)).unwrap();
    assert_eq!(json, r.report_json);
    assert!(json.contains(&format!("\"schema\": \"{REPORT_SCHEMA}\"")));
    assert!(json.contains(&format!("\"sha256\": \"{}\"", telemetry.sha256)));
    assert!(json.contains(&format!("\"sha256\": \"{}\"", plot.sha256)));
    assert!(json.contains(&format!("\"run_a\": \"{:016x}\"", r.replay.run_a_hash)));
    assert!(json.contains("\"bit_exact\": true"));
    assert!(json.contains(&format!("\"peak_g\": {}", p.peak_g)));
    assert!(json.contains(&format!("\"hic15\": {}", i.hic15)));
    assert!(json.contains(&format!("\"passed\": {}", r.safety_passed)));
    assert!(
        !json.contains(&out.display().to_string()),
        "no absolute paths"
    );
    let opens = json.matches('{').count();
    assert_eq!(opens, json.matches('}').count());

    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn replay_is_bit_exact_across_runs_directories_and_reruns() {
    let a_dir = scratch("replay_a");
    let b_dir = scratch("replay_b");
    let spec = quick("replay", 12.0);
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();
    let a = run_ok(&spec, &a_dir, &mut db_a);
    let b = run_ok(&spec, &b_dir, &mut db_b);

    assert_eq!(a.replay, b.replay);
    assert_eq!(a.pulse, b.pulse);
    assert_eq!(a.injury, b.injury);
    assert_eq!(a.energy, b.energy);
    assert_eq!(a.pulse.peak_g.to_bits(), b.pulse.peak_g.to_bits());
    for file in [TELEMETRY_FILE, PLOT_FILE, REPORT_FILE] {
        assert_eq!(
            read(&a.job_dir.join(file)),
            read(&b.job_dir.join(file)),
            "{file} differs between runs"
        );
    }

    // Re-running into the same directory replaces the files with identical bytes and
    // keeps the asset ids.
    let again = run_ok(&spec, &a_dir, &mut db_a);
    assert_eq!(db_a.asset_count(), 3);
    for (x, y) in a.artifacts.iter().zip(&again.artifacts) {
        assert_eq!(x.asset_id, y.asset_id);
        assert_eq!(x.sha256, y.sha256);
    }
    assert_eq!(dir_listing(&a_dir), vec!["replay"]);

    // A different spec changes the replay hash.
    let other = run_ok(&quick("replay_other", 12.5), &b_dir, &mut db_b);
    assert_ne!(other.replay.run_a_hash, a.replay.run_a_hash);
    assert_eq!(db_b.asset_count(), 6);

    let _ = std::fs::remove_dir_all(&a_dir);
    let _ = std::fs::remove_dir_all(&b_dir);
}

#[test]
fn peak_g_delta_v_and_injury_scale_with_impact_speed() {
    let out = scratch("scaling");
    let mut db = AssetDb::new();
    let speeds = [6.0, 10.0, 14.0];
    let reports: Vec<CrashTelemetryReport> = speeds
        .iter()
        .enumerate()
        .map(|(k, &v)| run_ok(&quick(&format!("speed_{k}"), v), &out, &mut db))
        .collect();
    for (w, s) in reports.windows(2).zip(speeds.windows(2)) {
        let (lo, hi) = (&w[0], &w[1]);
        assert!(
            hi.pulse.peak_g > lo.pulse.peak_g * 1.2,
            "peak g {} @ {} m/s vs {} @ {} m/s",
            hi.pulse.peak_g,
            s[1],
            lo.pulse.peak_g,
            s[0]
        );
        assert!(hi.pulse.delta_v_mps > lo.pulse.delta_v_mps);
        assert!(hi.pulse.max_crush_m > lo.pulse.max_crush_m);
        assert!(hi.injury.hic15 > lo.injury.hic15);
        assert!(hi.injury.asi > lo.injury.asi);
        assert!(hi.energy.dissipated_j > lo.energy.dissipated_j);
        assert!(hi.pulse.first_contact_s < lo.pulse.first_contact_s);
    }
    // A linear crush zone: peak deceleration is close to proportional to speed.
    let ratio = reports[2].pulse.peak_g / reports[0].pulse.peak_g;
    assert!(
        (ratio - 14.0 / 6.0).abs() < 0.35 * 14.0 / 6.0,
        "ratio {ratio}"
    );
    // Heavier vehicle on the same crush zone: lower peak g.
    let mut heavy = quick("heavy", 10.0);
    heavy.vehicle_mass_kg = 2400.0;
    let heavy = run_ok(&heavy, &out, &mut db);
    assert!(heavy.pulse.peak_g < reports[1].pulse.peak_g);
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn oblique_barrier_adds_a_lateral_pulse() {
    let out = scratch("oblique");
    let mut db = AssetDb::new();
    let frontal = run_ok(&quick("frontal", 10.0), &out, &mut db);
    let mut spec = quick("oblique", 10.0);
    spec.barrier_angle_deg = 20.0;
    let oblique = run_ok(&spec, &out, &mut db);
    let lateral = |r: &CrashTelemetryReport| {
        r.telemetry_csv
            .lines()
            .skip(1)
            .map(|l| l.split(',').nth(7).unwrap().parse::<f64>().unwrap().abs())
            .fold(0.0_f64, f64::max)
    };
    assert!(
        lateral(&frontal) < 1e-3,
        "frontal lateral {}",
        lateral(&frontal)
    );
    assert!(
        lateral(&oblique) > 0.5,
        "oblique lateral {}",
        lateral(&oblique)
    );
    assert!(oblique.pulse.peak_g < frontal.pulse.peak_g);
    assert!(oblique.replay.bit_exact);

    // ASI weighting: the bridge's z channel is lateral (EN 1317 9 g limit) and y is
    // vertical (10 g). The run is planar, so the vertical channel is zero and the reported
    // ASI must match the CFC 60 x / lateral channels from the CSV weighted as (x, lateral,
    // vertical) -- not with the lateral pulse divided by the vertical limit.
    let col = |r: &CrashTelemetryReport, c: usize| -> Vec<f64> {
        r.telemetry_csv
            .lines()
            .skip(1)
            .map(|l| l.split(',').nth(c).unwrap().parse::<f64>().unwrap())
            .collect()
    };
    let vy = col(&oblique, 3);
    assert!(
        vy.iter().all(|v| v.abs() < 1e-9),
        "oblique run has a vertical velocity"
    );
    let ax = col(&oblique, 6);
    let lat = col(&oblique, 7);
    let zero = vec![0.0; ax.len()];
    let dt = spec.dt;
    let expected = injury::asi(&ax, &lat, &zero, dt).unwrap();
    let misweighted = injury::asi(&ax, &zero, &lat, dt).unwrap();
    let tol = 1e-4 * expected.max(1.0);
    assert!(
        (oblique.injury.asi - expected).abs() < tol,
        "asi {} != lateral-weighted {expected}",
        oblique.injury.asi
    );
    assert!(
        (expected - misweighted).abs() > 100.0 * tol,
        "lateral pulse too small to tell the 9 g and 10 g limits apart: {expected} vs {misweighted}"
    );
    let _ = std::fs::remove_dir_all(&out);
}

/// Runs `spec` into `run_dir`, expects a refusal, and checks that neither the database
/// nor the listing of `watch_dir` changed.
fn assert_refused_untouched(
    spec: &CrashTelemetrySpec,
    run_dir: &Path,
    watch_dir: &Path,
    what: &str,
) -> CrashTelemetryError {
    let mut db = AssetDb::new();
    let seed_id = db.upsert(
        "seed://keep",
        AssetKind::Generic,
        b"keep".to_vec(),
        Default::default(),
    );
    let before = dir_listing(watch_dir);
    let err = match run_crash_telemetry_bridge(spec, run_dir, &mut db) {
        Ok(_) => panic!("{what}: accepted"),
        Err(e) => e,
    };
    assert_eq!(db.asset_count(), 1, "{what}: db changed");
    assert_eq!(db.get_by_uri("seed://keep").map(|r| r.id), Some(seed_id));
    assert_eq!(dir_listing(watch_dir), before, "{what}: files written");
    err
}

#[test]
fn invalid_specs_are_refused_before_anything_is_written() {
    let out = scratch("invalid");
    type Mutate = fn(&mut CrashTelemetrySpec);
    let cases: Vec<(&str, Mutate)> = vec![
        ("nan mass", |s| s.vehicle_mass_kg = f64::NAN),
        ("inf mass", |s| s.vehicle_mass_kg = f64::INFINITY),
        ("tiny mass", |s| s.vehicle_mass_kg = 10.0),
        ("huge mass", |s| s.vehicle_mass_kg = 1.0e6),
        ("nan speed", |s| s.initial_speed_mps = f64::NAN),
        ("zero speed", |s| s.initial_speed_mps = 0.0),
        ("negative speed", |s| s.initial_speed_mps = -5.0),
        ("too fast", |s| s.initial_speed_mps = 31.0),
        ("over capacity", |s| s.initial_speed_mps = 28.0),
        ("inf angle", |s| s.barrier_angle_deg = f64::NEG_INFINITY),
        ("steep angle", |s| s.barrier_angle_deg = 60.0),
        ("negative angle", |s| s.barrier_angle_deg = -1.0),
        ("no gap", |s| s.barrier_gap_m = 0.0),
        ("far barrier", |s| s.barrier_gap_m = 5.0),
        ("soft crush", |s| s.crush_stiffness_kn_per_m = 1.0),
        ("nan crush", |s| s.crush_stiffness_kn_per_m = f64::NAN),
        ("damping", |s| s.crush_damping_ratio = 2.0),
        ("nan damping", |s| s.crush_damping_ratio = f64::NAN),
        ("zero dt", |s| s.dt = 0.0),
        ("nan dt", |s| s.dt = f64::NAN),
        ("dt under J211 rate", |s| s.dt = 1.0e-3),
        ("dt too small", |s| s.dt = 1.0e-6),
        ("zero steps", |s| s.steps = 0),
        ("few steps", |s| s.steps = 10),
        ("many steps", |s| s.steps = 1_000_000),
        ("usize max steps", |s| s.steps = usize::MAX),
        ("short duration", |s| {
            s.dt = 1.0e-4;
            s.steps = 300;
        }),
        ("empty name", |s| s.name.clear()),
        ("traversal name", |s| s.name = "../escape".into()),
        ("dotdot name", |s| s.name = "..".into()),
        ("absolute name", |s| s.name = "/etc/passwd".into()),
        ("windows abs name", |s| s.name = "C:\\x".into()),
        ("separator name", |s| s.name = "a/b".into()),
        ("control name", |s| s.name = "a\u{0}b".into()),
        ("newline name", |s| s.name = "a\nb".into()),
        ("unicode name", |s| s.name = "crash\u{2215}x".into()),
        ("reserved name", |s| s.name = "NUL".into()),
        ("long name", |s| s.name = "x".repeat(65)),
    ];
    for (what, mutate) in cases {
        let mut spec = quick("valid", 10.0);
        mutate(&mut spec);
        let err = assert_refused_untouched(&spec, &out, &out, what);
        assert!(
            matches!(err, CrashTelemetryError::InvalidSpec(_)),
            "{what}: {err:?}"
        );
    }
    assert!(dir_listing(&out).is_empty());
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn unsafe_output_paths_are_refused() {
    let out = scratch("paths");
    let spec = quick("paths", 10.0);
    for bad in [
        out.join("..").join("escape"),
        out.join("a").join("..").join(".."),
        PathBuf::from(""),
        out.join("ctl\u{7}dir"),
    ] {
        let err = assert_refused_untouched(&spec, &bad, &out, &bad.display().to_string());
        assert!(
            matches!(err, CrashTelemetryError::InvalidPath(_)),
            "{}: {err:?}",
            bad.display()
        );
    }
    // A regular file where out_dir should be.
    let file = out.join("plain_file");
    std::fs::write(&file, b"x").unwrap();
    let err = assert_refused_untouched(&spec, &file, &out, "file out_dir");
    assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
    assert_eq!(read(&file), b"x");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn failed_commit_rolls_back_files_and_database() {
    let out = scratch("rollback");
    let mut db = AssetDb::new();
    let spec = quick("rollback", 10.0);
    let first = run_ok(&spec, &out, &mut db);
    let before: Vec<Vec<u8>> = first.artifacts.iter().map(|a| read(&a.path)).collect();
    let ids: Vec<_> = first.artifacts.iter().map(|a| a.asset_id).collect();

    // Make one artifact target a directory: the commit must fail and leave everything as is.
    let report_path = first.job_dir.join(REPORT_FILE);
    std::fs::remove_file(&report_path).unwrap();
    std::fs::create_dir(&report_path).unwrap();
    let mut changed = spec.clone();
    changed.initial_speed_mps = 11.0;
    let err = run_crash_telemetry_bridge(&changed, &out, &mut db).unwrap_err();
    assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
    assert!(std::fs::symlink_metadata(&report_path).unwrap().is_dir());
    assert_eq!(read(&first.job_dir.join(TELEMETRY_FILE)), before[0]);
    assert_eq!(read(&first.job_dir.join(PLOT_FILE)), before[1]);
    assert_eq!(db.asset_count(), 3);
    for (a, id) in first.artifacts.iter().zip(&ids) {
        let rec = db.get_by_uri(&a.uri).unwrap();
        assert_eq!(rec.id, *id);
        assert_eq!(sha256_hex(&rec.payload), a.sha256, "db payload rolled back");
    }
    assert_eq!(dir_listing(&out), vec!["rollback"], "staging cleaned up");
    let _ = std::fs::remove_dir_all(&out);
}

#[cfg(unix)]
#[test]
fn symlinked_out_dir_job_dir_and_artifacts_are_refused() {
    use std::os::unix::fs::symlink;
    let dir = scratch("symlink");
    let victim = dir.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"keep").unwrap();
    let spec = quick("sym", 10.0);

    // out_dir itself is a symlink (also with trailing slash / dot).
    let out_link = dir.join("out_link");
    symlink(&victim, &out_link).unwrap();
    for out in [
        out_link.clone(),
        PathBuf::from(format!("{}/", out_link.display())),
        PathBuf::from(format!("{}/.", out_link.display())),
    ] {
        let mut db = AssetDb::new();
        let err = run_crash_telemetry_bridge(&spec, &out, &mut db).unwrap_err();
        assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
        assert_eq!(db.asset_count(), 0);
    }
    assert_eq!(dir_listing(&victim), vec!["keep.txt"]);

    // out_dir is below a symlinked ancestor: nothing may be created through the link.
    for out in [
        out_link.join("nested"),
        out_link.join("nested").join("deeper"),
    ] {
        let mut db = AssetDb::new();
        let err = run_crash_telemetry_bridge(&spec, &out, &mut db).unwrap_err();
        assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
        assert_eq!(db.asset_count(), 0);
        assert_eq!(dir_listing(&victim), vec!["keep.txt"]);
    }
    // Also when the out_dir already exists behind the symlinked ancestor.
    std::fs::create_dir(victim.join("existing")).unwrap();
    for out in [
        out_link.join("existing"),
        out_link.join("existing").join("nested"),
    ] {
        let mut db = AssetDb::new();
        let err = run_crash_telemetry_bridge(&spec, &out, &mut db).unwrap_err();
        assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
        assert_eq!(db.asset_count(), 0);
        assert_eq!(dir_listing(&victim.join("existing")), Vec::<String>::new());
    }
    std::fs::remove_dir(victim.join("existing")).unwrap();

    // The job directory is a symlink inside a real out_dir.
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    symlink(&victim, out.join("sym")).unwrap();
    let mut db = AssetDb::new();
    let err = run_crash_telemetry_bridge(&spec, &out, &mut db).unwrap_err();
    assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
    assert_eq!(db.asset_count(), 0);
    assert_eq!(dir_listing(&victim), vec!["keep.txt"]);

    // An artifact target inside a real job directory is a symlink.
    std::fs::remove_file(out.join("sym")).unwrap();
    let job = out.join("sym");
    std::fs::create_dir(&job).unwrap();
    symlink(victim.join("keep.txt"), job.join(TELEMETRY_FILE)).unwrap();
    let err = run_crash_telemetry_bridge(&spec, &out, &mut db).unwrap_err();
    assert!(matches!(err, CrashTelemetryError::Io { .. }), "{err:?}");
    assert_eq!(db.asset_count(), 0);
    assert_eq!(read(&victim.join("keep.txt")), b"keep");
    assert!(
        std::fs::symlink_metadata(job.join(TELEMETRY_FILE))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(dir_listing(&out), vec!["sym"], "staging cleaned up");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn csv_acceleration_column_matches_velocity_differences() {
    let out = scratch("csv_accel");
    let mut db = AssetDb::new();
    let spec = quick("csv_accel", 9.0);
    let r = run_ok(&spec, &out, &mut db);
    let rows: Vec<Vec<f64>> = r
        .telemetry_csv
        .lines()
        .skip(1)
        .map(|l| {
            l.split(',')
                .take(14)
                .map(|v| v.parse::<f64>().unwrap())
                .collect()
        })
        .collect();
    // Before contact the vehicle coasts at v0 with no crush.
    let contact = r.pulse.first_contact_s.unwrap();
    for row in rows.iter().filter(|row| row[1] + spec.dt < contact) {
        assert!((row[2] - spec.initial_speed_mps).abs() < 1e-6, "{row:?}");
        assert!(row[5].abs() < 1e-6 && row[9].abs() < 1e-6, "{row:?}");
    }
    // The raw accel column is the backward difference of cabin vx (to CSV rounding).
    for w in rows.windows(2) {
        let a_g = (w[1][2] - w[0][2]) / spec.dt / STANDARD_G;
        assert!(
            (a_g - w[1][5]).abs() < 2e-6 / spec.dt / STANDARD_G + 1e-5,
            "{a_g} vs {}",
            w[1][5]
        );
    }
    let _ = std::fs::remove_dir_all(&out);
}
