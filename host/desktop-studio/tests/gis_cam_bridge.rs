//! IW8-G: GIS terrain <-> B-rep kernel / CAM CNC toolpath / AssetDb bridge.
//!
//! Builds a real `gis_core` DEM, a `brep_kernel` stock block and relief
//! envelope, a verified `cam` 3-axis ball-nose surfacing program, and
//! publishes G-code, elevation/toolpath summaries and a SHA-256 manifest
//! into `AssetDb`.

#[path = "../src/gis_cam_bridge.rs"]
mod gis_cam_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use cam::{SurfaceStrategy, ToolMove, parse_gcode_rs274};
use gis_cam_bridge::{
    BOUNDS_TOL_MM, GOUGE_TOL_MM, GisCamBridgeError, GisCamBridgeReport, GisCamBridgeSpec, HillSpec,
    MANIFEST_SCHEMA, MAX_GRID_DIM, MAX_HILLS, MAX_NAME_LEN, ROLES, SAFE_CLEARANCE_MM,
    TerrainSource, URI_PREFIX, artifact_file_names, bridge_uri_prefix, run_gis_cam_bridge,
    validate_name, validate_out_dir,
};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8g-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run_demo(tag: &str, name: &str) -> (PathBuf, AssetDb, GisCamBridgeReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_gis_cam_bridge(&GisCamBridgeSpec::demo(name), &dir, &mut db)
        .expect("demo bridge run succeeds");
    (dir, db, report)
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every file under `dir` (relative path -> bytes), sorted.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(dir)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel, read(&path)));
            }
        }
    }
    out.sort();
    out
}

/// `(uri, sha256)` of every record under the bridge prefix for `name`.
fn db_snapshot(db: &AssetDb, name: &str) -> Vec<(String, String)> {
    let prefix = format!("{}/", bridge_uri_prefix(name));
    let mut v: Vec<_> = db
        .records()
        .filter(|r| r.uri.starts_with(&prefix))
        .map(|r| (r.uri.clone(), sha256_hex(&r.payload)))
        .collect();
    v.sort();
    v
}

/// Extracts the number following `"key": ` in a JSON text.
fn json_num(text: &str, key: &str) -> f64 {
    let pat = format!("\"{key}\": ");
    let start = text
        .find(&pat)
        .unwrap_or_else(|| panic!("{key} missing in {text}"))
        + pat.len();
    let rest = &text[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+')))
        .unwrap_or(rest.len());
    rest[..end]
        .parse()
        .unwrap_or_else(|e| panic!("{key}: {e} in {:?}", &rest[..end]))
}

fn flat_spec(name: &str) -> GisCamBridgeSpec {
    let mut spec = GisCamBridgeSpec::demo(name);
    spec.ncols = 6;
    spec.nrows = 5;
    spec.source = TerrainSource::Explicit {
        elevations_m: vec![250.0; 30],
    };
    spec
}

// -------------------------------------------------------------- happy path

#[test]
fn demo_run_publishes_all_artifacts_with_dependency_edges() {
    let (dir, db, report) = run_demo("happy", "ridge_relief");
    let job = dir.join("ridge_relief");
    assert_eq!(report.out_dir, job);
    assert_eq!(report.name, "ridge_relief");
    assert_eq!(report.artifacts.len(), ROLES.len());

    let names = artifact_file_names("ridge_relief");
    for (i, role) in ROLES.iter().enumerate() {
        let a = report.artifact(role).expect("artifact present");
        assert_eq!(a.file, names[i]);
        assert_eq!(a.path, job.join(&names[i]));
        assert_eq!(a.uri, format!("{URI_PREFIX}/ridge_relief/{}", names[i]));
        let bytes = read(&a.path);
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        let rec = db.get_by_uri(&a.uri).expect("published");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some(*role));
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
        assert_eq!(
            rec.metadata.get("bridge").map(String::as_str),
            Some("gis_cam")
        );
    }
    assert_eq!(report.artifact("gcode").unwrap().kind, AssetKind::Script);
    assert_eq!(
        report.artifact("manifest").unwrap().kind,
        AssetKind::Generic
    );
    assert!(report.artifact("nope").is_none());

    // Exactly the four files, no leftover staging directory.
    let files: Vec<String> = tree(&dir).into_iter().map(|(p, _)| p).collect();
    let expected: Vec<String> = {
        let mut v: Vec<String> = names.iter().map(|n| format!("ridge_relief/{n}")).collect();
        v.sort();
        v
    };
    assert_eq!(files, expected);

    let id = |role: &str| report.artifact(role).unwrap().asset_id;
    assert_eq!(db.dependencies(id("gcode")), vec![id("elevation")]);
    let tp: BTreeSet<_> = db.dependencies(id("toolpath")).into_iter().collect();
    assert_eq!(tp, BTreeSet::from([id("elevation"), id("gcode")]));
    let man: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    assert_eq!(
        man,
        BTreeSet::from([id("elevation"), id("gcode"), id("toolpath")])
    );
    assert!(db.dependencies(id("elevation")).is_empty());
    let dependents: BTreeSet<_> = db.dependents(id("elevation")).into_iter().collect();
    assert_eq!(
        dependents,
        BTreeSet::from([id("gcode"), id("toolpath"), id("manifest")])
    );
    assert_eq!(db.asset_count(), 4);
}

#[test]
fn manifest_lists_sha256_of_every_other_artifact() {
    let (_dir, _db, report) = run_demo("manifest", "mesa");
    let manifest = String::from_utf8(read(&report.artifact("manifest").unwrap().path)).unwrap();
    assert_eq!(manifest, report.manifest_json);
    assert!(manifest.contains(&format!("\"schema\": \"{MANIFEST_SCHEMA}\"")));
    assert!(manifest.contains("\"uri_prefix\": \"cam://gis_terrain/mesa\""));
    for role in ["elevation", "gcode", "toolpath"] {
        let a = report.artifact(role).unwrap();
        let row = format!(
            "{{\"role\": \"{role}\", \"file\": \"{}\", \"kind\": \"{}\", \"bytes\": {}, \"sha256\": \"{}\"}}",
            a.file,
            a.kind.as_str(),
            a.byte_len,
            a.sha256
        );
        assert!(manifest.contains(&row), "missing {row} in {manifest}");
    }
    assert!(!manifest.contains("\"role\": \"manifest\""));
    let tp = &report.toolpath_json;
    assert!(tp.contains(&format!(
        "\"sha256\": \"{}\"",
        report.artifact("gcode").unwrap().sha256
    )));
}

#[test]
fn gcode_round_trips_and_matches_reported_motion() {
    let (_dir, _db, report) = run_demo("gcode", "canyon");
    let spec = GisCamBridgeSpec::demo("canyon");
    let text = String::from_utf8(read(&report.artifact("gcode").unwrap().path)).unwrap();
    assert_eq!(text, report.gcode);
    let parsed = parse_gcode_rs274(&text).expect("G-code parses");
    assert!(parsed.metric_mm && parsed.absolute_mode && parsed.has_program_end);
    assert_eq!(parsed.spindle_rpm, Some(spec.spindle_rpm));
    assert_eq!(parsed.line_count, report.toolpath.gcode_lines);
    let rapids = parsed
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::Rapid { .. }))
        .count();
    let feeds = parsed
        .moves
        .iter()
        .filter(|m| matches!(m, ToolMove::Linear { .. }))
        .count();
    assert_eq!(rapids, report.toolpath.rapid_moves);
    assert_eq!(feeds, report.toolpath.feed_moves);
    // A real 3-axis program: many moves change Z together with XY.
    let mut prev: Option<[f64; 3]> = None;
    let mut contouring = 0usize;
    for m in &parsed.moves {
        if let ToolMove::Linear { x, y, z, .. } = *m {
            if let Some(p) = prev
                && (z - p[2]).abs() > 1e-4
                && ((x - p[0]).abs() > 1e-4 || (y - p[1]).abs() > 1e-4)
            {
                contouring += 1;
            }
            prev = Some([x, y, z]);
        } else if let ToolMove::Rapid { x, y, z } = *m {
            prev = Some([x, y, z]);
        }
    }
    assert!(contouring > 100, "only {contouring} 3-axis moves");
    assert!(report.toolpath.cut_length_mm > report.model.size_x_mm * 10.0);
    assert!(report.toolpath.estimated_cut_minutes > 0.0);
    let tp = &report.toolpath_json;
    assert_eq!(json_num(tp, "rapid_moves") as usize, rapids);
    assert_eq!(json_num(tp, "feed_moves") as usize, feeds);
    assert!(tp.contains("\"strategy\": \"parallel_raster\""));
}

// ---------------------------------------------------------- determinism

#[test]
fn repeated_runs_are_byte_identical() {
    let (dir_a, db_a, a) = run_demo("det-a", "twin");
    let (dir_b, db_b, b) = run_demo("det-b", "twin");
    assert_eq!(a.gcode, b.gcode);
    assert_eq!(a.elevation_json, b.elevation_json);
    assert_eq!(a.toolpath_json, b.toolpath_json);
    assert_eq!(a.manifest_json, b.manifest_json);
    assert_eq!(a.elevation, b.elevation);
    assert_eq!(a.model, b.model);
    assert_eq!(a.toolpath, b.toolpath);
    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(db_snapshot(&db_a, "twin"), db_snapshot(&db_b, "twin"));
    for (x, y) in a.artifacts.iter().zip(&b.artifacts) {
        assert_eq!(
            (x.role, &x.sha256, x.byte_len),
            (y.role, &y.sha256, y.byte_len)
        );
    }
}

#[test]
fn rerun_into_same_dir_is_idempotent_and_upserts_in_place() {
    let dir = scratch("rerun");
    let mut db = AssetDb::new();
    let spec = GisCamBridgeSpec::demo("again");
    let first = run_gis_cam_bridge(&spec, &dir, &mut db).expect("first run");
    let files_first = tree(&dir);
    let second = run_gis_cam_bridge(&spec, &dir, &mut db).expect("second run");
    assert_eq!(tree(&dir), files_first);
    assert_eq!(db.asset_count(), 4);
    for (x, y) in first.artifacts.iter().zip(&second.artifacts) {
        assert_eq!(x.asset_id, y.asset_id);
        assert_eq!(x.sha256, y.sha256);
    }

    // A different spec replaces the files in place under the same URIs.
    let mut changed = spec.clone();
    changed.vertical_exaggeration = 2.0;
    let third = run_gis_cam_bridge(&changed, &dir, &mut db).expect("third run");
    assert_eq!(db.asset_count(), 4);
    assert_ne!(
        third.artifact("gcode").unwrap().sha256,
        first.artifact("gcode").unwrap().sha256
    );
    for a in &third.artifacts {
        assert_eq!(sha256_hex(&read(&a.path)), a.sha256);
        assert_eq!(
            sha256_hex(&db.get_by_uri(&a.uri).unwrap().payload),
            a.sha256
        );
    }
    assert_eq!(tree(&dir).len(), 4);
}

#[test]
fn different_terrain_changes_every_derived_digest() {
    let (_d1, _db1, a) = run_demo("diff-a", "hills");
    let dir = scratch("diff-b");
    let mut db = AssetDb::new();
    let mut spec = GisCamBridgeSpec::demo("hills");
    if let TerrainSource::Procedural { hills, .. } = &mut spec.source {
        hills[0].amplitude_m = 60.0;
    }
    let b = run_gis_cam_bridge(&spec, &dir, &mut db).expect("variant run");
    assert_ne!(a.elevation.dem_ascii_sha256, b.elevation.dem_ascii_sha256);
    for role in ROLES {
        assert_ne!(
            a.artifact(role).unwrap().sha256,
            b.artifact(role).unwrap().sha256,
            "{role}"
        );
    }
}

// ------------------------------------------------------------ invariants

#[test]
fn elevation_statistics_and_model_mapping_are_consistent() {
    let (_dir, _db, r) = run_demo("elev", "stats");
    let spec = GisCamBridgeSpec::demo("stats");
    let e = &r.elevation;
    assert_eq!((e.ncols, e.nrows), (17, 13));
    assert!(e.min_elevation_m < e.mean_elevation_m && e.mean_elevation_m < e.max_elevation_m);
    // Ramp + hills: the 45 m hill dominates the 12 m basin.
    assert!(e.max_elevation_m > 820.0 + 30.0, "{e:?}");
    assert!(e.min_elevation_m < 820.0, "{e:?}");
    assert!(0.0 <= e.min_slope_deg && e.min_slope_deg <= e.mean_slope_deg);
    assert!(e.mean_slope_deg <= e.max_slope_deg && e.max_slope_deg < 90.0);
    assert!(e.max_slope_deg > 1.0);
    assert!(0.0 <= e.min_hillshade && e.min_hillshade < e.max_hillshade);
    assert!(e.max_hillshade <= 1.0);
    assert_eq!(e.dem_ascii_sha256.len(), 64);

    let m = &r.model;
    let scale = 64.0 / (16.0 * 25.0);
    assert!((m.scale_mm_per_m - scale).abs() < 1e-12);
    assert!((m.size_x_mm - 64.0).abs() < 1e-9);
    assert!((m.size_y_mm - 48.0).abs() < 1e-9);
    assert!((m.cell_mm - 4.0).abs() < 1e-9);
    assert!((m.min_z_mm - spec.base_thickness_mm).abs() < 1e-9);
    let relief = (e.max_elevation_m - e.min_elevation_m) * scale * spec.vertical_exaggeration;
    assert!((m.relief_mm - relief).abs() < 1e-9);
    assert!((m.max_z_mm - (spec.base_thickness_mm + relief)).abs() < 1e-9);
    assert!((m.stock_top_mm - (m.max_z_mm + spec.stock_allowance_mm)).abs() < 1e-9);
    assert_eq!(m.vertex_count, 17 * 13);
    assert_eq!(m.triangle_count, 2 * 16 * 12);

    let j = &r.elevation_json;
    assert!(j.contains("\"kind\": \"elevation_summary\""));
    assert!(j.contains("\"kind\": \"procedural\", \"hills\": 3"));
    assert!((json_num(j, "min") - e.min_elevation_m).abs() < 1e-6);
    assert!((json_num(j, "relief_mm") - m.relief_mm).abs() < 1e-6);
    assert!(j.contains(&e.dem_ascii_sha256));
}

#[test]
fn brep_volumes_and_bounds_bracket_the_terrain() {
    let (_dir, _db, r) = run_demo("brep", "solids");
    let m = &r.model;
    let s = &r.stock_solid;
    assert_eq!((s.faces, s.vertices, s.edges), (6, 8, 12));
    let stock_vol = m.size_x_mm * m.size_y_mm * m.stock_top_mm;
    assert!((s.volume_mm3 - stock_vol).abs() < 1e-6 * stock_vol);
    assert_eq!(s.bounds_min, [0.0, 0.0, 0.0]);
    assert!((s.bounds_max[2] - m.stock_top_mm).abs() < 1e-9);

    let env = &r.envelope_solid;
    assert!(env.faces > 6, "relief envelope has {} faces", env.faces);
    assert!(env.bounds_max[2] <= m.max_z_mm + 1e-9);
    assert!(env.bounds_max[2] >= m.max_z_mm - 1e-9);
    // terrain <= envelope <= stock, and the base slab is always included.
    let base_slab = m.size_x_mm * m.size_y_mm * m.min_z_mm;
    assert!(base_slab < m.terrain_volume_mm3);
    assert!(m.terrain_volume_mm3 < env.volume_mm3);
    assert!(env.volume_mm3 < s.volume_mm3);
    assert!(r.elevation_json.contains("\"relief_envelope_solid\""));
    let removed = json_num(&r.elevation_json, "ideal_removed_volume_mm3");
    assert!((removed - (s.volume_mm3 - m.terrain_volume_mm3)).abs() < 1e-3);
}

#[test]
fn toolpath_stays_inside_stock_and_above_terrain() {
    let (_dir, _db, r) = run_demo("bounds", "bounded");
    let m = &r.model;
    let t = &r.toolpath;
    let [x0, y0, z0, x1, y1, z1] = t.feed_extents_mm;
    assert!(x0 >= -BOUNDS_TOL_MM && y0 >= -BOUNDS_TOL_MM);
    assert!(x1 <= m.size_x_mm + BOUNDS_TOL_MM && y1 <= m.size_y_mm + BOUNDS_TOL_MM);
    // The raster covers (almost) the whole footprint.
    assert!(x1 - x0 > 0.9 * m.size_x_mm && y1 - y0 > 0.9 * m.size_y_mm);
    assert!(z0 >= m.min_z_mm - GOUGE_TOL_MM, "tip z {z0} below terrain");
    assert!(z1 <= t.safe_z_mm + BOUNDS_TOL_MM);
    assert!((t.safe_z_mm - (m.stock_top_mm + SAFE_CLEARANCE_MM)).abs() < 1e-9);
    assert!(t.min_rapid_z_mm >= m.stock_top_mm - BOUNDS_TOL_MM);
    assert_eq!(t.backplot_gouges, 0);
    assert_eq!(t.backplot_rapid_crashes, 0);
    assert!(t.backplot_contact_moves > 0 && t.backplot_samples > 0);
    assert!(t.max_surface_error_mm <= 0.02 + 1e-12);
    assert!(t.min_tip_z_mm >= m.min_z_mm - GOUGE_TOL_MM);

    // Independent re-check over every G-code move.
    let parsed = parse_gcode_rs274(&r.gcode).unwrap();
    for mv in &parsed.moves {
        match *mv {
            ToolMove::Rapid { z, .. } => assert!(z >= m.stock_top_mm - BOUNDS_TOL_MM),
            ToolMove::Linear { x, y, z, feed } => {
                assert!(feed > 0.0);
                assert!((-BOUNDS_TOL_MM..=m.size_x_mm + BOUNDS_TOL_MM).contains(&x));
                assert!((-BOUNDS_TOL_MM..=m.size_y_mm + BOUNDS_TOL_MM).contains(&y));
                assert!(z >= m.min_z_mm - GOUGE_TOL_MM && z <= t.safe_z_mm + BOUNDS_TOL_MM);
            }
            _ => {}
        }
    }
}

#[test]
fn flat_explicit_terrain_machines_a_level_plane() {
    let dir = scratch("flat");
    let mut db = AssetDb::new();
    let spec = flat_spec("plain");
    let r = run_gis_cam_bridge(&spec, &dir, &mut db).expect("flat terrain run");
    assert_eq!(r.elevation.min_elevation_m, 250.0);
    assert_eq!(r.elevation.max_elevation_m, 250.0);
    assert!(r.elevation.max_slope_deg.abs() < 1e-9);
    assert_eq!(r.model.relief_mm, 0.0);
    assert!(r.elevation_json.contains("\"kind\": \"explicit\""));
    // The envelope collapses to the base slab box.
    assert_eq!(r.envelope_solid.faces, 6);
    let slab = r.model.size_x_mm * r.model.size_y_mm * spec.base_thickness_mm;
    assert!((r.envelope_solid.volume_mm3 - slab).abs() < 1e-6 * slab);
    assert!((r.model.terrain_volume_mm3 - slab).abs() < 1e-6 * slab);
    // Ball tip rides the plane at the base thickness.
    let [_, _, z0, ..] = r.toolpath.feed_extents_mm;
    assert!((z0 - spec.base_thickness_mm).abs() < 0.02, "{z0}");
}

#[test]
fn explicit_grid_orientation_is_north_up() {
    // Elevation rises to the north: row 0 (northern edge) is highest, so the
    // model must rise along +Y.
    let dir = scratch("north");
    let mut db = AssetDb::new();
    let mut spec = flat_spec("north_up");
    let elev: Vec<f64> = (0..5)
        .flat_map(|row| std::iter::repeat_n(100.0 + 10.0 * (4 - row) as f64, 6))
        .collect();
    spec.source = TerrainSource::Explicit { elevations_m: elev };
    let r = run_gis_cam_bridge(&spec, &dir, &mut db).expect("north-up run");
    let parsed = parse_gcode_rs274(&r.gcode).unwrap();
    let (mut south, mut north) = (f64::INFINITY, f64::NEG_INFINITY);
    for mv in &parsed.moves {
        if let ToolMove::Linear { y, z, .. } = *mv {
            if y < 0.1 * r.model.size_y_mm {
                south = south.min(z);
            }
            if y > 0.9 * r.model.size_y_mm && z < r.model.stock_top_mm {
                north = north.max(z);
            }
        }
    }
    assert!(north > south + 0.5 * r.model.relief_mm, "{south} {north}");
}

#[test]
fn waterline_strategy_is_supported_and_deterministic() {
    let mut spec = GisCamBridgeSpec::demo("contours");
    spec.strategy = SurfaceStrategy::Waterline;
    spec.scallop_height_mm = 0.2;
    spec.tolerance_mm = 0.02;
    let run = |tag: &str| {
        let dir = scratch(tag);
        let mut db = AssetDb::new();
        run_gis_cam_bridge(&spec, &dir, &mut db).expect("waterline run")
    };
    let a = run("wl-a");
    let b = run("wl-b");
    assert_eq!(a.gcode, b.gcode);
    assert!(a.toolpath_json.contains("\"strategy\": \"waterline\""));
    assert_eq!(a.toolpath.backplot_gouges, 0);
    assert!(a.toolpath.feed_extents_mm[2] >= a.model.min_z_mm - GOUGE_TOL_MM);
}

// ------------------------------------------------------ fail-closed specs

/// A named in-place edit of a valid spec that must make it invalid.
type Mutation = Box<dyn Fn(&mut GisCamBridgeSpec)>;

fn assert_invalid(spec: &GisCamBridgeSpec, what: &str) {
    let dir = scratch("invalid");
    let mut db = AssetDb::new();
    let err = run_gis_cam_bridge(spec, &dir, &mut db).expect_err(what);
    assert!(
        matches!(err, GisCamBridgeError::InvalidSpec(_)),
        "{what}: {err}"
    );
    assert!(!err.to_string().is_empty());
    assert_eq!(db.asset_count(), 0, "{what}");
    assert!(tree(&dir).is_empty(), "{what}");
}

#[test]
fn non_finite_values_are_rejected() {
    let base = GisCamBridgeSpec::demo("nan");
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let cases: Vec<(&str, Mutation)> = vec![
            ("cellsize", Box::new(move |s| s.cellsize_m = bad)),
            ("xll", Box::new(move |s| s.xllcorner_m = bad)),
            ("yll", Box::new(move |s| s.yllcorner_m = bad)),
            ("model", Box::new(move |s| s.model_size_x_mm = bad)),
            ("exag", Box::new(move |s| s.vertical_exaggeration = bad)),
            ("base", Box::new(move |s| s.base_thickness_mm = bad)),
            ("allow", Box::new(move |s| s.stock_allowance_mm = bad)),
            ("tool", Box::new(move |s| s.tool_diameter_mm = bad)),
            ("scallop", Box::new(move |s| s.scallop_height_mm = bad)),
            ("tol", Box::new(move |s| s.tolerance_mm = bad)),
            ("feed", Box::new(move |s| s.feed_rate_mm_min = bad)),
            ("azimuth", Box::new(move |s| s.hillshade.azimuth_deg = bad)),
            ("zfactor", Box::new(move |s| s.hillshade.z_factor = bad)),
            (
                "base_elev",
                Box::new(move |s| {
                    if let TerrainSource::Procedural {
                        base_elevation_m, ..
                    } = &mut s.source
                    {
                        *base_elevation_m = bad;
                    }
                }),
            ),
            (
                "slope",
                Box::new(move |s| {
                    if let TerrainSource::Procedural { slope_x, .. } = &mut s.source {
                        *slope_x = bad;
                    }
                }),
            ),
            (
                "hill",
                Box::new(move |s| {
                    if let TerrainSource::Procedural { hills, .. } = &mut s.source {
                        hills[1].amplitude_m = bad;
                    }
                }),
            ),
            (
                "hill_radius",
                Box::new(move |s| {
                    if let TerrainSource::Procedural { hills, .. } = &mut s.source {
                        hills[0].radius_frac = bad;
                    }
                }),
            ),
        ];
        for (what, mutate) in cases {
            let mut spec = base.clone();
            mutate(&mut spec);
            assert_invalid(&spec, &format!("{what}={bad}"));
        }
        let mut spec = flat_spec("nan_cell");
        if let TerrainSource::Explicit { elevations_m } = &mut spec.source {
            elevations_m[17] = bad;
        }
        assert_invalid(&spec, &format!("explicit elevation {bad}"));
    }
}

#[test]
fn out_of_range_dimensions_and_counts_are_rejected() {
    let base = GisCamBridgeSpec::demo("range");
    let cases: Vec<(&str, Mutation)> = vec![
        ("ncols small", Box::new(|s| s.ncols = 2)),
        ("nrows zero", Box::new(|s| s.nrows = 0)),
        ("ncols big", Box::new(|s| s.ncols = MAX_GRID_DIM + 1)),
        ("nrows huge", Box::new(|s| s.nrows = usize::MAX)),
        ("cellsize zero", Box::new(|s| s.cellsize_m = 0.0)),
        ("cellsize negative", Box::new(|s| s.cellsize_m = -25.0)),
        ("corner", Box::new(|s| s.xllcorner_m = 1.0e9)),
        ("model tiny", Box::new(|s| s.model_size_x_mm = 1.0)),
        ("model huge", Box::new(|s| s.model_size_x_mm = 5000.0)),
        ("model y tiny", Box::new(|s| s.nrows = 3)),
        ("exag zero", Box::new(|s| s.vertical_exaggeration = 0.0)),
        (
            "exag negative",
            Box::new(|s| s.vertical_exaggeration = -1.0),
        ),
        ("exag huge", Box::new(|s| s.vertical_exaggeration = 1000.0)),
        ("base thin", Box::new(|s| s.base_thickness_mm = 0.0)),
        ("allowance", Box::new(|s| s.stock_allowance_mm = 0.0)),
        ("tool small", Box::new(|s| s.tool_diameter_mm = 0.1)),
        ("tool big", Box::new(|s| s.tool_diameter_mm = 100.0)),
        ("scallop zero", Box::new(|s| s.scallop_height_mm = 0.0)),
        ("tol >= scallop", Box::new(|s| s.tolerance_mm = 0.05)),
        ("tol tiny", Box::new(|s| s.tolerance_mm = 1e-6)),
        ("feed zero", Box::new(|s| s.feed_rate_mm_min = 0.0)),
        ("spindle zero", Box::new(|s| s.spindle_rpm = 0)),
        ("spindle huge", Box::new(|s| s.spindle_rpm = 1_000_000)),
        ("altitude", Box::new(|s| s.hillshade.altitude_deg = 95.0)),
        ("z_factor zero", Box::new(|s| s.hillshade.z_factor = 0.0)),
        ("z_factor huge", Box::new(|s| s.hillshade.z_factor = 1.0e4)),
        (
            "too many hills",
            Box::new(|s| {
                if let TerrainSource::Procedural { hills, .. } = &mut s.source {
                    let h = hills[0];
                    hills.resize(MAX_HILLS + 1, h);
                }
            }),
        ),
        (
            "hill outside",
            Box::new(|s| {
                if let TerrainSource::Procedural { hills, .. } = &mut s.source {
                    hills[0].center_x_frac = 1.5;
                }
            }),
        ),
        (
            "hill radius zero",
            Box::new(|s| {
                if let TerrainSource::Procedural { hills, .. } = &mut s.source {
                    hills[0].radius_frac = 0.0;
                }
            }),
        ),
        (
            "elevation overflow",
            Box::new(|s| {
                if let TerrainSource::Procedural { slope_x, .. } = &mut s.source {
                    *slope_x = 10.0;
                }
                s.cellsize_m = 1000.0;
            }),
        ),
        (
            "relief too tall",
            Box::new(|s| {
                s.vertical_exaggeration = 50.0;
            }),
        ),
        (
            "explicit length",
            Box::new(|s| {
                s.source = TerrainSource::Explicit {
                    elevations_m: vec![1.0; 10],
                };
            }),
        ),
        (
            "explicit magnitude",
            Box::new(|s| {
                let mut v = vec![1.0; 17 * 13];
                v[3] = 1.0e6;
                s.source = TerrainSource::Explicit { elevations_m: v };
            }),
        ),
    ];
    for (what, mutate) in cases {
        let mut spec = base.clone();
        mutate(&mut spec);
        assert_invalid(&spec, what);
    }
}

#[test]
fn unsafe_names_are_rejected() {
    for name in [
        "",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "-flag",
        "has space",
        "dot.name",
        "CON",
        "lpt1",
        "nul",
        "uni\u{e9}",
        "nul\0byte",
    ] {
        assert!(validate_name(name).is_err(), "{name:?}");
        assert_invalid(&GisCamBridgeSpec::demo(name), &format!("name {name:?}"));
    }
    let long = "a".repeat(MAX_NAME_LEN + 1);
    assert!(validate_name(&long).is_err());
    assert!(validate_name(&"a".repeat(MAX_NAME_LEN)).is_ok());
    assert!(validate_name("terrain_01-b").is_ok());
}

#[test]
fn path_traversal_in_out_dir_is_rejected() {
    let base = scratch("traversal");
    let mut db = AssetDb::new();
    let spec = GisCamBridgeSpec::demo("trav");
    for out in [
        base.join("..").join("escaped"),
        base.join("sub").join("..").join("..").join("x"),
        PathBuf::from("..").join("x"),
    ] {
        assert!(validate_out_dir(&out).is_err(), "{}", out.display());
        let err = run_gis_cam_bridge(&spec, &out, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::InvalidSpec(_)), "{err}");
    }
    let ctrl = base.join("bad\nname");
    assert!(matches!(
        run_gis_cam_bridge(&spec, &ctrl, &mut db),
        Err(GisCamBridgeError::InvalidSpec(_))
    ));
    assert!(validate_out_dir(Path::new("")).is_err());
    assert_eq!(db.asset_count(), 0);
    assert!(tree(&base).is_empty());
    assert!(!base.parent().unwrap().join("escaped").exists());

    // A nested, not-yet-existing output directory is created.
    let nested = base.join("a").join("b");
    let r = run_gis_cam_bridge(&spec, &nested, &mut db).expect("nested out dir");
    assert_eq!(r.out_dir, nested.join("trav"));
}

#[test]
fn canonicalized_out_dir_works_with_per_segment_joins() {
    let base = std::fs::canonicalize(scratch("canon")).expect("canonicalize");
    let out = base.join("deliver").join("terrain");
    let mut db = AssetDb::new();
    let r = run_gis_cam_bridge(&GisCamBridgeSpec::demo("canon"), &out, &mut db)
        .expect("canonical out dir");
    for a in &r.artifacts {
        assert!(a.path.starts_with(&out));
        assert_eq!(sha256_hex(&read(&a.path)), a.sha256);
    }
}

#[test]
fn failure_after_publish_stage_rolls_back_db_and_files() {
    // The job path exists as a regular file, so the write fails after the
    // staged AssetDb publish: the caller's db and the directory stay intact.
    let dir = scratch("rollback");
    let mut db = AssetDb::new();
    let (_d, _db2, prior) = run_demo("rollback-prior", "keep");
    // Seed db with an unrelated asset and a previous run under another name.
    let spec_other = GisCamBridgeSpec::demo("other");
    run_gis_cam_bridge(&spec_other, &dir, &mut db).expect("other run");
    let before_db = db_snapshot(&db, "other");
    let before_count = db.asset_count();
    std::fs::write(dir.join("blocked"), b"not a directory").unwrap();
    let before_files = tree(&dir);

    let err = run_gis_cam_bridge(&GisCamBridgeSpec::demo("blocked"), &dir, &mut db).unwrap_err();
    assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
    assert_eq!(db.asset_count(), before_count);
    assert_eq!(db_snapshot(&db, "other"), before_db);
    assert!(db_snapshot(&db, "blocked").is_empty());
    assert_eq!(tree(&dir), before_files);
    assert!(!prior.artifacts.is_empty());

    // An artifact target that is a directory is refused and the previous
    // files of an existing job are left untouched.
    let job = dir.join("other");
    let toolpath = job.join(artifact_file_names("other")[2].as_str());
    std::fs::remove_file(&toolpath).unwrap();
    std::fs::create_dir(&toolpath).unwrap();
    let before_files = tree(&dir);
    let mut changed = spec_other.clone();
    changed.vertical_exaggeration = 2.0;
    let err = run_gis_cam_bridge(&changed, &dir, &mut db).unwrap_err();
    assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
    assert_eq!(db_snapshot(&db, "other"), before_db);
    assert_eq!(tree(&dir), before_files);
}

#[test]
fn cam_failure_leaves_nothing_behind() {
    // A 25 mm ball over a 10 mm, 3 x 3 cell relief: the generated program
    // gouges the coarse terrain, the surface backplot catches it and the run
    // fails closed before anything is written or published.
    let dir = scratch("camfail");
    let mut db = AssetDb::new();
    let mut spec = GisCamBridgeSpec::demo("tiny_model");
    spec.ncols = 3;
    spec.nrows = 3;
    spec.model_size_x_mm = 10.0;
    spec.tool_diameter_mm = 25.0;
    spec.scallop_height_mm = 1.0;
    spec.tolerance_mm = 0.5;
    let err = run_gis_cam_bridge(&spec, &dir, &mut db).unwrap_err();
    match &err {
        GisCamBridgeError::Cam(m) => assert!(m.contains("surface backplot"), "{m}"),
        other => panic!("expected a CAM backplot failure, got {other}"),
    }
    assert_eq!(db.asset_count(), 0);
    assert!(tree(&dir).is_empty());
}

#[test]
fn error_display_names_the_stage() {
    let cases = [
        (
            GisCamBridgeError::InvalidSpec("x".into()),
            "invalid GIS CAM spec",
        ),
        (GisCamBridgeError::Terrain("x".into()), "terrain analysis"),
        (GisCamBridgeError::Brep("x".into()), "B-rep"),
        (GisCamBridgeError::Cam("x".into()), "CAM toolpath"),
        (
            GisCamBridgeError::Io {
                path: "p".into(),
                message: "m".into(),
            },
            "I/O error at p: m",
        ),
        (GisCamBridgeError::AssetDb("x".into()), "asset database"),
    ];
    for (err, needle) in cases {
        assert!(err.to_string().contains(needle), "{err}");
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn spec_helpers_are_consistent() {
    let spec = GisCamBridgeSpec::demo("helpers");
    assert!(spec.validate().is_ok());
    assert_eq!(spec.cell_count(), 17 * 13);
    assert!((spec.scale_mm_per_m() - 0.16).abs() < 1e-12);
    assert!((spec.model_size_y_mm() - 48.0).abs() < 1e-9);
    assert_eq!(bridge_uri_prefix("helpers"), "cam://gis_terrain/helpers");
    let hill = HillSpec {
        center_x_frac: 0.5,
        center_y_frac: 0.5,
        amplitude_m: 1.0,
        radius_frac: 0.2,
    };
    let mut s = spec.clone();
    s.source = TerrainSource::Procedural {
        base_elevation_m: 0.0,
        slope_x: 0.0,
        slope_y: 0.0,
        hills: vec![hill; MAX_HILLS],
    };
    assert!(s.validate().is_ok());
}

// ------------------------------------------------------------- symlinks

#[cfg(unix)]
mod symlinks {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn symlinked_out_dir_is_refused() {
        let base = scratch("sym-out");
        let target = base.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = base.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        let err = run_gis_cam_bridge(&GisCamBridgeSpec::demo("s1"), &link, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
        assert_eq!(db.asset_count(), 0);
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());

        // A trailing separator must not let the link through.
        let trailing = PathBuf::from(format!("{}/", link.display()));
        let err =
            run_gis_cam_bridge(&GisCamBridgeSpec::demo("s1"), &trailing, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());
    }

    #[test]
    fn symlinked_ancestor_is_refused() {
        let base = scratch("sym-anc");
        let target = base.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = base.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        let out = link.join("nested").join("deeper");
        let err = run_gis_cam_bridge(&GisCamBridgeSpec::demo("s2"), &out, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());
        assert_eq!(db.asset_count(), 0);
    }

    #[test]
    fn symlinked_job_dir_is_refused() {
        let out = scratch("sym-job");
        let target = out.join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        symlink(&target, out.join("s3")).unwrap();
        let mut db = AssetDb::new();
        let err = run_gis_cam_bridge(&GisCamBridgeSpec::demo("s3"), &out, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
        assert!(std::fs::read_dir(&target).unwrap().next().is_none());
        assert_eq!(db.asset_count(), 0);
    }

    #[test]
    fn symlinked_artifact_target_is_refused() {
        let out = scratch("sym-file");
        let mut db = AssetDb::new();
        let spec = GisCamBridgeSpec::demo("s4");
        run_gis_cam_bridge(&spec, &out, &mut db).expect("first run");
        let before_db = db_snapshot(&db, "s4");

        let victim = out.join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let gcode = out.join("s4").join(artifact_file_names("s4")[1].as_str());
        std::fs::remove_file(&gcode).unwrap();
        symlink(&victim, &gcode).unwrap();
        let before_files = tree(&out.join("s4"));

        let mut changed = spec.clone();
        changed.feed_rate_mm_min = 900.0;
        let err = run_gis_cam_bridge(&changed, &out, &mut db).unwrap_err();
        assert!(matches!(err, GisCamBridgeError::Io { .. }), "{err}");
        assert_eq!(read(&victim), b"precious");
        assert_eq!(db_snapshot(&db, "s4"), before_db);
        assert_eq!(tree(&out.join("s4")), before_files);
    }
}
