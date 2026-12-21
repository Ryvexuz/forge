//! IW8-D: Crash Race <-> Crash-Sim / Game-Runtime / MediaIO / AssetDb bridge.
//!
//! Runs whole races through the real `crash_race` logic with `crash_sim` barrier impacts and
//! `game_runtime` tick scheduling, checks the standings / lap / points / rating invariants,
//! byte-exact repeatability, the published JSON / PNG / manifest artifacts and their `AssetDb`
//! records, and the fail-closed refusals (invalid specs, NaN, traversal, symlinks, rollback).

// The IW8-wire step registers this module in the library; until then it is compiled straight
// into this test crate, where not every public helper is exercised.
#[allow(dead_code)]
#[path = "../src/crash_race_bridge.rs"]
mod crash_race_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use crash_race::race_points::PointsTable;
use crash_race_bridge::{
    CarSpec, CrashRaceBridgeError, CrashRaceBridgeReport, CrashRaceBridgeSpec, IncidentSpec,
    MANIFEST_FILE, MANIFEST_SCHEMA, SUMMARY_FILE, TELEMETRY_FILE, TELEMETRY_SCHEMA,
    bridge_uri_prefix, run_crash_race_bridge, stadium_track_text,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png_raw;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8d-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run_ok(spec: &CrashRaceBridgeSpec, out: &Path, db: &mut AssetDb) -> CrashRaceBridgeReport {
    run_crash_race_bridge(spec, out, db).unwrap_or_else(|e| panic!("bridge failed: {e}"))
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

/// A short two-lap race without incidents, for the refusal and rollback tests.
fn quick(name: &str) -> CrashRaceBridgeSpec {
    let mut spec = CrashRaceBridgeSpec::sprint(name);
    spec.laps = 1;
    spec.track_text = stadium_track_text(120.0, 40.0, 12.0, 10.0);
    spec.incidents.clear();
    spec.tick_hz = 30;
    spec.frame_stride = 3;
    spec
}

fn assert_invalid_spec(spec: &CrashRaceBridgeSpec, needle: &str) {
    let out = scratch("invalid");
    let mut db = AssetDb::new();
    match run_crash_race_bridge(spec, &out, &mut db) {
        Err(CrashRaceBridgeError::InvalidSpec(m)) => {
            assert!(m.contains(needle), "message {m:?} lacks {needle:?}");
        }
        other => panic!("expected InvalidSpec({needle}), got {other:?}"),
    }
    assert!(
        db.get_by_uri(&format!(
            "{}/{TELEMETRY_FILE}",
            bridge_uri_prefix(&spec.name)
        ))
        .is_none()
    );
    assert!(dir_listing(&out).is_empty(), "nothing written on refusal");
}

#[test]
fn sprint_race_publishes_telemetry_summary_and_manifest() {
    let out = scratch("happy");
    let mut db = AssetDb::new();
    let spec = CrashRaceBridgeSpec::sprint("sprint_happy");
    let r = run_ok(&spec, &out, &mut db);

    // Track facts.
    assert_eq!(r.track.point_count, 16);
    assert_eq!(r.track.checkpoint_count, 2);
    assert!(
        r.track.length_m > 900.0 && r.track.length_m < 1000.0,
        "{}",
        r.track.length_m
    );
    assert!(r.track.min_speed_mps > 0.0 && r.track.max_speed_mps <= spec.v_max);
    assert!(r.track.min_speed_mps < r.track.max_speed_mps);
    assert!(r.track.checkpoint_s_m.windows(2).all(|w| w[0] < w[1]));
    assert!(r.track.ideal_lap_ms > 10_000);

    // Runtime tick / frame scheduling.
    let stride = u64::from(spec.frame_stride);
    assert_eq!(
        r.frame_count as u64,
        r.ticks / stride + 1 + u64::from(!r.ticks.is_multiple_of(stride))
    );
    assert!(r.ticks as f64 / f64::from(spec.tick_hz) <= spec.max_race_s);

    // Both incidents happened, one survivable and one fatal (crush threshold decides).
    assert_eq!(r.incidents.len(), 2);
    for inc in &r.incidents {
        assert_eq!(inc.retired, inc.max_crush_m >= spec.dnf_crush_m, "{inc:?}");
        assert!(inc.closing_speed_mps > 0.0 && inc.closing_speed_mps < inc.impact_speed_mps);
        let expect = inc.impact_speed_mps * inc.glance_deg.to_radians().sin();
        assert!((inc.closing_speed_mps - expect).abs() < 1e-9);
        assert!(inc.first_contact_s > 0.0);
        assert!(inc.peak_g > 1.0, "{inc:?}");
        assert!(inc.max_crush_m > 0.0 && inc.max_beam_strain > 0.0);
        // The barrier stopped the closing motion and the filtered pulse agrees with it.
        assert!(inc.measured_delta_v_mps >= inc.closing_speed_mps * 0.99);
        assert!(
            (inc.delta_v_mps - inc.measured_delta_v_mps).abs() < 0.1 * inc.measured_delta_v_mps,
            "{inc:?}"
        );
        assert!(inc.substeps >= 4);
    }
    let light = r
        .incidents
        .iter()
        .find(|i| i.car_id == 11)
        .expect("car 11 incident");
    let heavy = r
        .incidents
        .iter()
        .find(|i| i.car_id == 42)
        .expect("car 42 incident");
    assert!(!light.retired && light.time_loss_s > spec.recovery_s);
    assert!(heavy.retired && heavy.time_loss_s == 0.0);
    assert!(heavy.max_crush_m > light.max_crush_m);
    assert_eq!(r.car(42).unwrap().status, "dnf");
    assert_eq!(r.car(42).unwrap().time_ms, heavy.at_ms);
    assert_eq!(r.car(11).unwrap().status, "finished");

    // Artifacts on disk match the report and the database.
    assert_eq!(r.artifacts.len(), 3);
    let prefix = bridge_uri_prefix(&spec.name);
    for a in &r.artifacts {
        let bytes = read(&a.path);
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        assert_eq!(a.uri, format!("{prefix}/{}", a.file));
        let rec = db.get_by_uri(&a.uri).expect("published");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata["sha256"], a.sha256);
        assert_eq!(rec.metadata["role"], a.role);
        assert_eq!(rec.metadata["source"], "crash_race");
    }
    assert_eq!(dir_listing(&r.job_dir), {
        let mut v = vec![
            MANIFEST_FILE.to_string(),
            SUMMARY_FILE.to_string(),
            TELEMETRY_FILE.to_string(),
        ];
        v.sort();
        v
    });
    assert_eq!(
        dir_listing(&out),
        vec![spec.name.clone()],
        "no staging leftovers"
    );

    // Dependency edges.
    let t = r.artifact("telemetry").unwrap();
    let s = r.artifact("summary").unwrap();
    let m = r.artifact("manifest").unwrap();
    assert_eq!(s.kind, AssetKind::Texture);
    assert_eq!(db.dependencies(s.asset_id), vec![t.asset_id]);
    let mut mdeps = db.dependencies(m.asset_id);
    mdeps.sort();
    let mut want = vec![t.asset_id, s.asset_id];
    want.sort();
    assert_eq!(mdeps, want);
    assert!(db.dependencies(t.asset_id).is_empty());

    // Telemetry JSON content.
    let tj = &r.telemetry_json;
    assert_eq!(tj.as_bytes(), read(&t.path).as_slice());
    assert!(tj.contains(&format!("\"schema\": \"{TELEMETRY_SCHEMA}\"")));
    assert!(tj.contains("\"name\": \"sprint_happy\""));
    assert_eq!(tj.matches("\"tick\": ").count(), r.frame_count);
    assert!(tj.contains(&format!(
        "\"runtime_checksum\": \"{:016x}\"",
        r.replay.runtime_checksum
    )));
    assert!(tj.contains(&format!("\"state_hash\": \"{:016x}\"", heavy.state_hash)));
    assert!(!tj.contains("NaN") && !tj.contains("inf") && !tj.contains("-0.000"));
    assert!(tj.ends_with("}\n"));

    // Manifest lists the SHA-256 of telemetry and summary.
    let mj = &r.manifest_json;
    assert_eq!(mj.as_bytes(), read(&m.path).as_slice());
    assert!(mj.contains(&format!("\"schema\": \"{MANIFEST_SCHEMA}\"")));
    assert!(mj.contains(&format!("\"sha256\": \"{}\"", t.sha256)));
    assert!(mj.contains(&format!("\"sha256\": \"{}\"", s.sha256)));
    assert!(mj.contains(&format!("\"bytes\": {}", t.byte_len)));
    assert!(mj.contains("\"retired\": 1"));
    let winner = r.standings[0].car_id;
    assert!(mj.contains(&format!("\"winner\": {winner}")));

    // Summary PNG decodes at the requested size and actually has a drawing on it.
    let decoded = decode_png_raw(&read(&s.path), &DecodeLimits::standard_4k()).expect("png");
    assert_eq!(
        (decoded.width, decoded.height),
        (spec.plot_width, spec.plot_height)
    );
    let distinct: BTreeSet<&[u8]> = decoded.data.chunks(4).collect();
    assert!(
        distinct.len() >= 8,
        "track colours, markers, bars: {}",
        distinct.len()
    );

    // Replay.
    assert!(r.replay.byte_exact);
    assert_eq!(r.replay.run_a_sha256, r.replay.run_b_sha256);
    assert_eq!(r.replay.run_a_sha256, t.sha256);
}

#[test]
fn standings_laps_points_and_ratings_are_consistent() {
    let out = scratch("invariants");
    let mut db = AssetDb::new();
    let spec = CrashRaceBridgeSpec::sprint("sprint_invariants");
    let r = run_ok(&spec, &out, &mut db);

    // Grid follows qualifying: fastest first, no time last; positions 1..n.
    let grid_ids: Vec<u32> = r.grid.iter().map(|g| g.car_id).collect();
    assert_eq!(grid_ids, vec![11, 7, 23, 42]);
    for (i, g) in r.grid.iter().enumerate() {
        assert_eq!(g.position as usize, i + 1);
        assert_eq!(r.car(g.car_id).unwrap().grid_position, g.position);
    }

    // Standings: positions 1..n, each car once, finishers by time then DNFs.
    let n = spec.cars.len();
    assert_eq!(r.standings.len(), n);
    let ids: BTreeSet<u32> = r.standings.iter().map(|s| s.car_id).collect();
    assert_eq!(ids.len(), n);
    for (i, s) in r.standings.iter().enumerate() {
        assert_eq!(s.position as usize, i + 1);
    }
    let first_dnf = r.standings.iter().position(|s| !s.classified).unwrap_or(n);
    assert!(r.standings[first_dnf..].iter().all(|s| !s.classified));
    let times: Vec<u64> = r.standings[..first_dnf]
        .iter()
        .map(|s| r.car(s.car_id).unwrap().time_ms)
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
    assert_eq!(r.standings[0].gap_to_leader_ms, Some(0));
    for s in &r.standings[1..first_dnf] {
        let gap = r.car(s.car_id).unwrap().time_ms - times[0];
        assert_eq!(s.gap_to_leader_ms, Some(gap as i64));
    }
    for s in &r.standings[first_dnf..] {
        assert_eq!(s.gap_to_leader_ms, None);
        assert_eq!(s.points, 0);
    }

    // Laps: every finisher ran exactly `laps` timed laps; sectors sum to the lap; the start
    // line crossing plus the laps is the finish time; best and theoretical best agree.
    for c in &r.cars {
        if c.status == "finished" {
            assert_eq!(c.laps_ms.len(), spec.laps as usize);
            let start = c.start_line_ms.expect("crossed the start line");
            assert_eq!(start + c.laps_ms.iter().sum::<u64>(), c.time_ms);
            assert!(c.distance_m >= f64::from(spec.laps) * r.track.length_m - 1e-6);
        } else {
            assert!(c.laps_ms.len() < spec.laps as usize);
        }
        for (lap, sectors) in c.laps_ms.iter().zip(&c.sectors_ms) {
            assert_eq!(sectors.len(), r.track.checkpoint_count + 1);
            assert_eq!(sectors.iter().sum::<u64>(), *lap);
            assert!(
                *lap >= r.track.ideal_lap_ms * 95 / 100,
                "lap {lap} beats the profile"
            );
        }
        assert_eq!(c.best_lap_ms, c.laps_ms.iter().copied().min());
        if let (Some(tb), Some(best)) = (c.theoretical_best_ms, c.best_lap_ms) {
            assert!(tb <= best);
        }
    }
    // The car hit at lap 2 lost the incident time on that lap.
    let hit = r.car(11).unwrap();
    let light = r.incidents.iter().find(|i| i.car_id == 11).unwrap();
    assert!(hit.laps_ms[1] as f64 >= hit.laps_ms[2] as f64 + 1000.0 * light.time_loss_s * 0.9);

    // Fastest lap is the minimum over every car, and it earns the bonus if classified.
    let (fl_car, fl_ms) = r.fastest_lap.expect("someone set a lap");
    let global = r.cars.iter().filter_map(|c| c.best_lap_ms).min().unwrap();
    assert_eq!(fl_ms, global);
    let table = PointsTable::standard();
    for s in &r.standings {
        let mut want = if s.classified {
            table.per_position[s.position as usize - 1]
        } else {
            0
        };
        if s.classified && s.car_id == fl_car {
            want += table.fastest_lap_bonus;
        }
        assert_eq!(s.points, want, "car {}", s.car_id);
    }

    // Championship after one race equals the race points, highest first.
    assert_eq!(r.championship.len(), n);
    for (id, pts) in &r.championship {
        assert_eq!(
            *pts,
            r.standings.iter().find(|s| s.car_id == *id).unwrap().points
        );
    }
    assert!(r.championship.windows(2).all(|w| w[0].1 >= w[1].1));

    // Elo: everyone starts at 1500 with the same provisional K, so the update is zero-sum,
    // the winner gains and the retired car loses.
    let sum: f64 = r.ratings.iter().map(|x| x.delta).sum();
    assert!(sum.abs() < 1e-9, "elo not zero-sum: {sum}");
    for x in &r.ratings {
        assert_eq!(x.before, 1500.0);
        assert!((x.after - x.before - x.delta).abs() < 1e-9);
    }
    let rating = |id: u32| r.ratings.iter().find(|x| x.car_id == id).unwrap().delta;
    assert!(rating(r.standings[0].car_id) > 0.0);
    assert!(rating(42) < 0.0);
}

#[test]
fn race_is_byte_for_byte_repeatable_and_republish_is_idempotent() {
    let spec = CrashRaceBridgeSpec::sprint("sprint_repeat");
    let (out_a, out_b) = (scratch("repeat-a"), scratch("repeat-b"));
    let (mut db_a, mut db_b) = (AssetDb::new(), AssetDb::new());
    let a = run_ok(&spec, &out_a, &mut db_a);
    let b = run_ok(&spec, &out_b, &mut db_b);
    assert_eq!(a.telemetry_json, b.telemetry_json);
    assert_eq!(a.manifest_json, b.manifest_json);
    assert_eq!(a.replay, b.replay);
    assert_eq!(a.incidents, b.incidents);
    for (x, y) in a.artifacts.iter().zip(&b.artifacts) {
        assert_eq!(x.sha256, y.sha256);
        assert_eq!(read(&x.path), read(&y.path));
    }

    // Publishing the same race again into the same place changes nothing.
    let versions: Vec<u64> = a
        .artifacts
        .iter()
        .map(|x| db_a.get_by_uri(&x.uri).unwrap().version)
        .collect();
    let again = run_ok(&spec, &out_a, &mut db_a);
    for (x, v) in again.artifacts.iter().zip(&versions) {
        let rec = db_a.get_by_uri(&x.uri).unwrap();
        assert_eq!(rec.version, *v, "{} re-versioned", x.uri);
    }
    assert_eq!(dir_listing(&out_a), vec![spec.name.clone()]);

    // A different field gives different telemetry.
    let mut other = spec.clone();
    other.cars[0].pace = 0.9;
    let c = run_ok(&other, &scratch("repeat-c"), &mut AssetDb::new());
    assert_ne!(c.telemetry_json, a.telemetry_json);
}

#[test]
fn clean_race_without_incidents_classifies_everyone() {
    let mut spec = quick("clean_race");
    spec.laps = 2;
    let r = run_ok(&spec, &scratch("clean"), &mut AssetDb::new());
    assert!(r.incidents.is_empty());
    assert!(r.standings.iter().all(|s| s.classified));
    assert!(
        r.cars
            .iter()
            .all(|c| c.status == "finished" && c.laps_ms.len() == 2)
    );
    // The quickest pace wins a clean race from pole.
    assert_eq!(r.standings[0].car_id, 11);
    let total: u32 = r.standings.iter().map(|s| s.points).sum();
    assert_eq!(total, 25 + 18 + 15 + 12 + 1);
}

#[test]
fn invalid_specs_are_refused_before_any_work() {
    let base = quick("refuse");

    let mut s = base.clone();
    s.mu = f64::NAN;
    assert_invalid_spec(&s, "mu must be finite");
    let mut s = base.clone();
    s.v_max = f64::INFINITY;
    assert_invalid_spec(&s, "v_max must be finite");
    let mut s = base.clone();
    s.cars[1].pace = f64::NAN;
    assert_invalid_spec(&s, "pace must be finite");
    let mut s = base.clone();
    s.cars[0].mass_kg = 10.0;
    assert_invalid_spec(&s, "mass_kg");
    let mut s = base.clone();
    s.laps = 0;
    assert_invalid_spec(&s, "laps");
    let mut s = base.clone();
    s.tick_hz = 5;
    assert_invalid_spec(&s, "tick_hz");
    let mut s = base.clone();
    s.frame_stride = 0;
    assert_invalid_spec(&s, "frame_stride");
    let mut s = base.clone();
    s.plot_width = 10_000;
    assert_invalid_spec(&s, "plot_width");
    let mut s = base.clone();
    s.max_race_s = 7200.0;
    s.tick_hz = 480;
    assert_invalid_spec(&s, "ticks exceeds");
    let mut s = base.clone();
    s.frame_stride = 1;
    s.max_race_s = 3000.0;
    assert_invalid_spec(&s, "telemetry frames");
    let mut s = base.clone();
    s.cars.truncate(1);
    assert_invalid_spec(&s, "car count");
    let mut s = base.clone();
    s.cars[1].car_id = s.cars[0].car_id;
    assert_invalid_spec(&s, "duplicate car_id");
    let mut s = base.clone();
    s.cars[0].quali_best_ms = Some(0);
    assert_invalid_spec(&s, "quali_best_ms");
    let mut s = base.clone();
    s.grid_columns = 0;
    assert_invalid_spec(&s, "grid_columns");

    let inc = IncidentSpec {
        car_id: 7,
        lap: 1,
        lap_fraction: 0.5,
        glance_deg: 10.0,
    };
    let mut s = base.clone();
    s.incidents = vec![IncidentSpec {
        car_id: 999,
        ..inc.clone()
    }];
    assert_invalid_spec(&s, "unknown car_id");
    let mut s = base.clone();
    s.incidents = vec![IncidentSpec {
        lap: 2,
        ..inc.clone()
    }];
    assert_invalid_spec(&s, "lap 2 out of range");
    let mut s = base.clone();
    s.incidents = vec![IncidentSpec {
        lap_fraction: 1.0,
        ..inc.clone()
    }];
    assert_invalid_spec(&s, "lap_fraction");
    let mut s = base.clone();
    s.incidents = vec![IncidentSpec {
        lap_fraction: f64::NAN,
        ..inc.clone()
    }];
    assert_invalid_spec(&s, "lap_fraction");
    let mut s = base.clone();
    s.incidents = vec![IncidentSpec {
        glance_deg: f64::NEG_INFINITY,
        ..inc.clone()
    }];
    assert_invalid_spec(&s, "glance_deg must be finite");
    let mut s = base.clone();
    s.incidents = vec![inc.clone(), inc.clone()];
    assert_invalid_spec(&s, "duplicates");
    let mut s = base.clone();
    s.incidents = vec![inc; 33];
    assert_invalid_spec(&s, "incidents exceeds");

    // Names that are paths or not portable.
    for bad in ["", "..", "a/b", "..\\x", "x.json", "CON", "-x", "car race"] {
        let mut s = base.clone();
        s.name = bad.to_string();
        assert_invalid_spec(&s, "name");
    }

    // Tracks the crash-race parser refuses, or too short / grid too long.
    let mut s = base.clone();
    s.track_text = "track 1\nwidth nan\n".to_string();
    assert_invalid_spec(&s, "track:");
    let mut s = base.clone();
    s.track_text = s.track_text.replace("track 1\n", "track 2\n");
    assert_invalid_spec(&s, "track:");
    let mut s = base.clone();
    s.track_text.clear();
    assert_invalid_spec(&s, "track_text");
    let mut s = base.clone();
    s.track_text = stadium_track_text(1.0, 0.5, 0.5, 0.1);
    s.mu = 3.0;
    assert_invalid_spec(&s, "ideal lap");
    let mut s = base.clone();
    s.track_text = stadium_track_text(120.0, 40.0, 12.0, 480.0);
    s.grid_columns = 1;
    assert_invalid_spec(&s, "grid distance");
}

#[test]
fn race_over_budget_fails_closed_and_leaves_db_untouched() {
    let mut spec = quick("over_budget");
    spec.laps = 20;
    spec.max_race_s = 10.0;
    let out = scratch("budget");
    let mut db = AssetDb::new();
    let before = run_ok(&quick("keep"), &out, &mut db);
    let snapshot: Vec<(String, u64)> = before
        .artifacts
        .iter()
        .map(|a| (a.uri.clone(), db.get_by_uri(&a.uri).unwrap().version))
        .collect();
    let err = run_crash_race_bridge(&spec, &out, &mut db).unwrap_err();
    assert!(
        matches!(&err, CrashRaceBridgeError::Race(m) if m.contains("max_race_s")),
        "{err}"
    );
    for (uri, v) in snapshot {
        assert_eq!(db.get_by_uri(&uri).unwrap().version, v);
    }
    assert!(
        db.get_by_uri(&format!(
            "{}/{TELEMETRY_FILE}",
            bridge_uri_prefix(&spec.name)
        ))
        .is_none()
    );
    assert_eq!(dir_listing(&out), vec!["keep".to_string()]);
}

#[test]
fn unsafe_output_paths_are_refused() {
    let spec = quick("paths");
    let mut db = AssetDb::new();
    let base = scratch("paths");
    for bad in [
        PathBuf::new(),
        base.join("..").join("escape"),
        base.join("a").join("..").join("b"),
        base.join("ctl\u{7}dir"),
    ] {
        let err = run_crash_race_bridge(&spec, &bad, &mut db).unwrap_err();
        assert!(
            matches!(err, CrashRaceBridgeError::InvalidPath(_)),
            "{} -> {err}",
            bad.display()
        );
    }
    // An out_dir that is a regular file.
    let file = base.join("plain_file");
    std::fs::write(&file, b"x").unwrap();
    let err = run_crash_race_bridge(&spec, &file, &mut db).unwrap_err();
    assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    assert!(
        db.get_by_uri(&format!("{}/{TELEMETRY_FILE}", bridge_uri_prefix("paths")))
            .is_none()
    );
    assert_eq!(dir_listing(&base), vec!["plain_file".to_string()]);
}

#[test]
fn blocked_artifact_rolls_back_files_and_database() {
    let out = scratch("rollback");
    let mut db = AssetDb::new();
    let first = run_ok(&quick("rollback"), &out, &mut db);
    let old: Vec<(PathBuf, Vec<u8>)> = first
        .artifacts
        .iter()
        .map(|a| (a.path.clone(), read(&a.path)))
        .collect();
    let versions: Vec<u64> = first
        .artifacts
        .iter()
        .map(|a| db.get_by_uri(&a.uri).unwrap().version)
        .collect();

    // A different race into the same job directory whose manifest target is now a directory.
    let mut changed = quick("rollback");
    changed.cars[0].pace = 0.8;
    let manifest = first.artifact("manifest").unwrap().path.clone();
    std::fs::remove_file(&manifest).unwrap();
    std::fs::create_dir(&manifest).unwrap();
    let err = run_crash_race_bridge(&changed, &out, &mut db).unwrap_err();
    assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    for ((path, bytes), a) in old.iter().zip(&first.artifacts) {
        if a.role == "manifest" {
            assert!(std::fs::symlink_metadata(path).unwrap().is_dir());
        } else {
            assert_eq!(&read(path), bytes, "{} changed", path.display());
        }
    }
    for (a, v) in first.artifacts.iter().zip(&versions) {
        assert_eq!(
            db.get_by_uri(&a.uri).unwrap().version,
            *v,
            "db not rolled back"
        );
    }
    assert_eq!(
        dir_listing(&out),
        vec!["rollback".to_string()],
        "staging removed"
    );

    // Clearing the blocker lets the changed race through, versioning the records.
    std::fs::remove_dir(&manifest).unwrap();
    let second = run_ok(&changed, &out, &mut db);
    assert_ne!(second.telemetry_json, first.telemetry_json);
    let t = second.artifact("telemetry").unwrap();
    assert_eq!(db.get_by_uri(&t.uri).unwrap().version, 2);
}

#[cfg(unix)]
#[test]
fn symlinked_out_dir_job_dir_and_artifacts_are_refused() {
    use std::os::unix::fs::symlink;
    let dir = scratch("symlink");
    let victim = dir.join("victim");
    std::fs::create_dir(&victim).unwrap();
    let spec = quick("linked");
    let mut db = AssetDb::new();

    // out_dir itself is a symlink (also with a trailing separator / dot).
    let out_link = dir.join("out_link");
    symlink(&victim, &out_link).unwrap();
    for p in [out_link.clone(), out_link.join(""), out_link.join(".")] {
        let err = run_crash_race_bridge(&spec, &p, &mut db).unwrap_err();
        assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    }
    // out_dir below a symlinked ancestor: nothing may be created through the link.
    let below = out_link.join("nested").join("deeper");
    let err = run_crash_race_bridge(&spec, &below, &mut db).unwrap_err();
    assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    assert!(dir_listing(&victim).is_empty(), "wrote through a symlink");

    // The job directory is a symlink inside a real out_dir.
    let real_out = dir.join("real_out");
    std::fs::create_dir(&real_out).unwrap();
    symlink(&victim, real_out.join("linked")).unwrap();
    let err = run_crash_race_bridge(&spec, &real_out, &mut db).unwrap_err();
    assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    assert!(dir_listing(&victim).is_empty());

    // One artifact is a symlink inside a real job directory.
    let out2 = dir.join("out2");
    let first = run_ok(&spec, &out2, &mut db);
    let target = first.artifact("summary").unwrap().path.clone();
    let outside = dir.join("outside.png");
    std::fs::write(&outside, b"keep me").unwrap();
    std::fs::remove_file(&target).unwrap();
    symlink(&outside, &target).unwrap();
    let mut changed = spec.clone();
    changed.cars[0].pace = 0.85;
    let err = run_crash_race_bridge(&changed, &out2, &mut db).unwrap_err();
    assert!(matches!(err, CrashRaceBridgeError::Io { .. }), "{err}");
    assert_eq!(read(&outside), b"keep me");
    assert!(
        std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let t = first.artifact("telemetry").unwrap();
    assert_eq!(read(&t.path), first.telemetry_json.as_bytes());
    assert_eq!(db.get_by_uri(&t.uri).unwrap().version, 1);
}

#[test]
fn heavier_glancing_blow_crushes_more() {
    // Same car, same place, steeper glance: more closing speed, more crush and peak g.
    let mut soft = quick("glance_soft");
    let car = CarSpec {
        car_id: 5,
        pace: 0.9,
        quali_best_ms: Some(20_000),
        mass_kg: 1200.0,
    };
    soft.cars.push(car);
    soft.dnf_crush_m = 0.6;
    soft.incidents = vec![IncidentSpec {
        car_id: 5,
        lap: 1,
        lap_fraction: 0.1,
        glance_deg: 4.0,
    }];
    let mut hard = soft.clone();
    hard.name = "glance_hard".into();
    hard.incidents[0].glance_deg = 16.0;
    let a = run_ok(&soft, &scratch("glance-a"), &mut AssetDb::new());
    let b = run_ok(&hard, &scratch("glance-b"), &mut AssetDb::new());
    let (ia, ib) = (&a.incidents[0], &b.incidents[0]);
    assert_eq!(ia.impact_speed_mps, ib.impact_speed_mps);
    assert!(ib.closing_speed_mps > ia.closing_speed_mps);
    assert!(ib.max_crush_m > ia.max_crush_m);
    assert!(ib.peak_g > ia.peak_g);
    assert!(ib.time_loss_s > ia.time_loss_s);
    assert!(!ia.retired && !ib.retired);
    assert!(b.car(5).unwrap().time_ms > a.car(5).unwrap().time_ms);
}
