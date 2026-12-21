//! IW5-E: parameterized CFD and multiphysics field studies rendered to heatmap
//! PNGs, probed and published into `AssetDb`.

#[path = "../src/sim_field_bridge.rs"]
mod sim_field_bridge;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use asset_db::{AssetDb, AssetKind};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};
use sim_field_bridge::{
    CFD_MAX_GRID, Colormap, FieldProbe, FieldStudyKind, FieldStudyOutput, HEATMAP_SIZE,
    SampleLayout, SolverDiagnostics, THERMAL_MAX_GRID, run_field_study, study_uri_prefix,
};

const TIME_BUDGET: Duration = Duration::from_secs(3);

fn probe(label: &str, u: f64, v: f64) -> FieldProbe {
    FieldProbe {
        label: label.to_string(),
        u,
        v,
    }
}

fn cfd_kind() -> FieldStudyKind {
    FieldStudyKind::CfdCavity {
        grid_n: 24,
        reynolds: 100.0,
        steps: 150,
    }
}

fn thermal_kind() -> FieldStudyKind {
    FieldStudyKind::ThermalElastic {
        grid_n: 8,
        hot_temp_k: 420.0,
        cold_temp_k: 300.0,
        slice_z: 0.5,
    }
}

fn timed_run(
    name: &str,
    kind: &FieldStudyKind,
    colormap: Colormap,
    probes: &[FieldProbe],
    db: &mut AssetDb,
) -> FieldStudyOutput {
    let start = Instant::now();
    let out = run_field_study(name, kind, colormap, probes, db).expect("field study runs");
    let elapsed = start.elapsed();
    assert!(
        elapsed < TIME_BUDGET,
        "{name} took {elapsed:?}, budget {TIME_BUDGET:?}"
    );
    out
}

/// Decodes the published PNG with `mediaio::png` and checks it is the exact
/// rendered RGBA image and not blank.
fn assert_valid_heatmap(out: &FieldStudyOutput) {
    let decoded =
        decode_png_raw(&out.png_bytes, &DecodeLimits::standard_4k()).expect("PNG decodes");
    assert_eq!(
        (decoded.width, decoded.height),
        (HEATMAP_SIZE, HEATMAP_SIZE)
    );
    assert_eq!((out.width, out.height), (HEATMAP_SIZE, HEATMAP_SIZE));
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);
    assert_eq!(
        decoded.data, out.rgba,
        "PNG round-trips the rendered pixels"
    );

    let pixels = decoded.data.as_chunks::<4>().0;
    assert!(pixels.iter().all(|p| p[3] == 255), "heatmap is opaque");
    let distinct: BTreeSet<[u8; 4]> = pixels.iter().copied().collect();
    assert!(
        distinct.len() >= 32,
        "heatmap has only {} distinct colors",
        distinct.len()
    );
    // The colormap extremes must both appear: the field spans min..max.
    assert!(distinct.contains(&out.colormap.map(0.0)));
    assert!(distinct.contains(&out.colormap.map(1.0)));
}

fn assert_stats(out: &FieldStudyOutput) {
    let s = out.stats;
    assert!(s.min.is_finite() && s.max.is_finite() && s.min < s.max);
    let values = &out.field.values;
    let n = values.len() as f64;
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mean = values.iter().sum::<f64>() / n;
    let l2 = values.iter().map(|v| v * v).sum::<f64>().sqrt();
    assert_eq!(s.min, min);
    assert_eq!(s.max, max);
    assert!((s.mean - mean).abs() <= 1e-12 * mean.abs().max(1.0));
    assert!((s.l2_norm - l2).abs() <= 1e-12 * l2.max(1.0));
    assert!(s.min <= s.mean && s.mean <= s.max);
}

/// Checks that the three artifacts are published under the study prefix and
/// match the returned output byte for byte.
fn assert_published(out: &FieldStudyOutput, db: &AssetDb) {
    let prefix = study_uri_prefix(&out.name);
    assert_eq!(out.png_uri, format!("{prefix}/heatmap.png"));
    assert_eq!(out.report_uri, format!("{prefix}/report.json"));
    assert_eq!(out.csv_uri, format!("{prefix}/probes.csv"));
    assert!(out.png_uri.starts_with("sim://field_study/"));

    let png = db.get_by_uri(&out.png_uri).expect("png published");
    assert_eq!(png.id, out.png_id);
    assert_eq!(png.kind, AssetKind::Texture);
    assert_eq!(png.payload.as_slice(), out.png_bytes.as_slice());
    assert_eq!(png.metadata.get("format").map(String::as_str), Some("png"));
    assert_eq!(
        png.metadata.get("colormap").map(String::as_str),
        Some(out.colormap.id())
    );
    assert_eq!(
        png.metadata.get("study_kind").map(String::as_str),
        Some(out.kind.id())
    );

    let report = db.get_by_uri(&out.report_uri).expect("report published");
    assert_eq!(report.id, out.report_id);
    assert_eq!(report.payload.as_slice(), out.report_json.as_bytes());
    assert_eq!(
        report.metadata.get("format").map(String::as_str),
        Some("json")
    );

    let csv = db.get_by_uri(&out.csv_uri).expect("csv published");
    assert_eq!(csv.id, out.csv_id);
    assert_eq!(csv.payload.as_slice(), out.probes_csv.as_bytes());
    assert_eq!(csv.metadata.get("format").map(String::as_str), Some("csv"));

    // Report contents reflect the solved field.
    let json = &out.report_json;
    assert!(json.contains(&format!("\"name\": \"{}\"", out.name)));
    assert!(json.contains(&format!("\"kind\": \"{}\"", out.kind.id())));
    assert!(json.contains(&format!("\"quantity\": \"{}\"", out.kind.quantity())));
    assert!(json.contains(&format!("\"unit\": \"{}\"", out.kind.unit())));
    assert!(json.contains(&format!("\"min\": {:e}", out.stats.min)));
    assert!(json.contains(&format!("\"max\": {:e}", out.stats.max)));
    assert!(json.contains(&format!("\"mean\": {:e}", out.stats.mean)));
    assert!(json.contains(&format!("\"l2_norm\": {:e}", out.stats.l2_norm)));
    assert!(json.contains(&format!(
        "\"png_fnv1a64\": \"{:016x}\"",
        asset_db::fnv1a_64(&out.png_bytes)
    )));

    // CSV has a header plus one row per probe, in order.
    let lines: Vec<&str> = out.probes_csv.lines().collect();
    assert_eq!(lines[0], "label,u,v,value");
    assert_eq!(lines.len(), out.probes.len() + 1);
    for (line, p) in lines[1..].iter().zip(&out.probes) {
        let cols: Vec<&str> = line.split(',').collect();
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[0], p.label);
        assert_eq!(cols[1].parse::<f64>().unwrap(), p.u);
        assert_eq!(cols[2].parse::<f64>().unwrap(), p.v);
        let value: f64 = cols[3].parse().unwrap();
        assert_eq!(value, p.value, "CSV value round-trips exactly");
        assert!(json.contains(&format!("\"label\": \"{}\"", p.label)));
    }
}

/// Re-running into a fresh database yields byte-identical artifacts, and
/// re-running into the same database leaves every record at version 1.
fn assert_deterministic(first: &FieldStudyOutput, db: &mut AssetDb, probes: &[FieldProbe]) {
    let mut fresh = AssetDb::new();
    let again = run_field_study(&first.name, &first.kind, first.colormap, probes, &mut fresh)
        .expect("re-run succeeds");
    assert_eq!(again.png_bytes, first.png_bytes);
    assert_eq!(again.report_json, first.report_json);
    assert_eq!(again.probes_csv, first.probes_csv);
    assert_eq!(again.field, first.field);

    let same = run_field_study(&first.name, &first.kind, first.colormap, probes, db)
        .expect("re-run into same db succeeds");
    assert_eq!(
        (same.png_id, same.report_id, same.csv_id),
        (first.png_id, first.report_id, first.csv_id)
    );
    for uri in [&first.png_uri, &first.report_uri, &first.csv_uri] {
        assert_eq!(db.get_by_uri(uri).unwrap().version, 1, "{uri} unchanged");
    }
}

#[test]
fn cfd_cavity_study_renders_probes_and_publishes() {
    let probes = vec![
        probe("center", 0.5, 0.5),
        // Exact cell center of sample (5, 7) on the 24x24 grid.
        probe("cell_5_7", 5.5 / 24.0, 7.5 / 24.0),
        // Halfway between the centers of cells (10, 20) and (11, 20).
        probe("mid_10_11_row20", 11.0 / 24.0, 20.5 / 24.0),
        probe("near_lid", 0.5, 0.97),
        probe("near_floor", 0.5, 0.03),
        probe("corner", 0.0, 1.0),
    ];
    let mut db = AssetDb::new();
    let out = timed_run(
        "cavity_re100",
        &cfd_kind(),
        Colormap::Viridis,
        &probes,
        &mut db,
    );

    assert_eq!((out.field.nx, out.field.ny), (24, 24));
    assert_eq!(out.field.layout, SampleLayout::CellCentered);
    assert!(out.field.values.iter().all(|&v| v >= 0.0));
    assert_stats(&out);
    // The lid drives the flow: the peak cell speed is a sizeable fraction of
    // the unit lid speed and cannot exceed it by much.
    assert!(
        out.stats.max > 0.3 && out.stats.max < 1.2,
        "{:?}",
        out.stats
    );
    match out.diagnostics {
        SolverDiagnostics::Cfd {
            steps,
            simulated_time,
            max_divergence,
        } => {
            assert_eq!(steps, 150);
            assert!(simulated_time > 0.0 && simulated_time.is_finite());
            assert!(max_divergence <= 1e-5);
        }
        SolverDiagnostics::Thermal { .. } => panic!("cfd study reported thermal diagnostics"),
    }

    // Probe interpolation.
    assert_eq!(out.probes.len(), probes.len());
    let value = |label: &str| out.probes.iter().find(|p| p.label == label).unwrap().value;
    let (cu, cv) = out.field.sample_position(5, 7);
    assert!((cu - 5.5 / 24.0).abs() < 1e-15 && (cv - 7.5 / 24.0).abs() < 1e-15);
    assert!((value("cell_5_7") - out.field.at(5, 7)).abs() < 1e-12);
    let mid = 0.5 * (out.field.at(10, 20) + out.field.at(11, 20));
    assert!((value("mid_10_11_row20") - mid).abs() < 1e-12);
    // (0, 1) lies outside the outer cell centers and clamps to the corner cell.
    assert!((value("corner") - out.field.at(0, 23)).abs() < 1e-12);
    let center = 0.25
        * (out.field.at(11, 11)
            + out.field.at(12, 11)
            + out.field.at(11, 12)
            + out.field.at(12, 12));
    assert!((value("center") - center).abs() < 1e-12);
    assert!(
        value("near_lid") > 2.0 * value("near_floor"),
        "flow near the lid ({}) should be faster than near the floor ({})",
        value("near_lid"),
        value("near_floor")
    );

    assert_valid_heatmap(&out);
    // Top rows (near the lid) are hotter on the colormap than bottom rows.
    let row_luma = |row: usize| -> u64 {
        out.rgba[row * HEATMAP_SIZE as usize * 4..(row + 1) * HEATMAP_SIZE as usize * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
            .sum()
    };
    assert!(row_luma(2) > row_luma(HEATMAP_SIZE as usize - 3));

    assert_published(&out, &db);
    assert_eq!(db.asset_count(), 3);
    assert_deterministic(&out, &mut db, &probes);
}

#[test]
fn thermal_elastic_study_matches_linear_conduction_and_publishes() {
    let probes = vec![
        probe("hot_end", 0.0, 0.5),
        probe("cold_end", 1.0, 0.5),
        probe("quarter", 0.25, 0.1),
        probe("off_grid", 0.37, 0.81),
        probe("center", 0.5, 0.5),
    ];
    let mut db = AssetDb::new();
    let kind = thermal_kind();
    let out = timed_run("box_slice", &kind, Colormap::Inferno, &probes, &mut db);

    assert_eq!((out.field.nx, out.field.ny), (9, 9));
    assert_eq!(out.field.layout, SampleLayout::NodeCentered);
    assert_stats(&out);
    // Ends are held at the prescribed temperatures.
    assert!((out.stats.max - 420.0).abs() < 1e-6, "{:?}", out.stats);
    assert!((out.stats.min - 300.0).abs() < 1e-6, "{:?}", out.stats);

    // With no source and insulated sides, conduction is linear in x, which
    // linear tets reproduce exactly. Bilinear probes must match it anywhere.
    let analytic = |u: f64| 420.0 + (300.0 - 420.0) * u;
    for p in &out.probes {
        assert!(
            (p.value - analytic(p.u)).abs() < 1e-6,
            "probe {} = {} K, expected {} K",
            p.label,
            p.value,
            analytic(p.u)
        );
    }
    // Node samples sit on the grid and match the probe interpolation exactly.
    let (nu, nv) = out.field.sample_position(2, 7);
    assert!((nu - 0.25).abs() < 1e-15 && (nv - 0.875).abs() < 1e-15);
    assert!((out.field.bilinear(nu, nv) - out.field.at(2, 7)).abs() < 1e-12);

    match out.diagnostics {
        SolverDiagnostics::Thermal {
            heat_in_w,
            max_von_mises_pa,
        } => {
            // Heat enters at the hot end and leaves at the cold end.
            assert!(heat_in_w[0] > 0.0 && heat_in_w[1] < 0.0, "{heat_in_w:?}");
            assert!((heat_in_w[0] + heat_in_w[1]).abs() < 1e-6 * heat_in_w[0]);
            // Both ends restrained against a 120 K rise: real thermal stress.
            assert!(max_von_mises_pa.is_finite() && max_von_mises_pa > 1e6);
        }
        SolverDiagnostics::Cfd { .. } => panic!("thermal study reported cfd diagnostics"),
    }

    assert_valid_heatmap(&out);
    // Hot end (left) maps brighter than cold end (right) on Inferno.
    let row = HEATMAP_SIZE as usize / 2;
    let px = |col: usize| {
        let o = (row * HEATMAP_SIZE as usize + col) * 4;
        u32::from(out.rgba[o]) + u32::from(out.rgba[o + 1]) + u32::from(out.rgba[o + 2])
    };
    assert!(px(1) > px(HEATMAP_SIZE as usize - 2));

    assert_published(&out, &db);
    assert_deterministic(&out, &mut db, &probes);

    // Slices at the bottom and top faces solve too; the field is uniform in z
    // for this problem, so they agree with the mid-plane.
    for slice_z in [0.0, 1.0] {
        let kind = FieldStudyKind::ThermalElastic {
            grid_n: 8,
            hot_temp_k: 420.0,
            cold_temp_k: 300.0,
            slice_z,
        };
        let edge = timed_run("box_face", &kind, Colormap::CoolWarm, &[], &mut db);
        for (a, b) in edge.field.values.iter().zip(&out.field.values) {
            assert!((a - b).abs() < 1e-6);
        }
        assert!(edge.probes_csv == "label,u,v,value\n");
    }
}

#[test]
fn colormaps_are_deterministic_and_distinct() {
    for cmap in [Colormap::Viridis, Colormap::Inferno, Colormap::CoolWarm] {
        assert_eq!(cmap.map(0.0), cmap.map(-1.0));
        assert_eq!(cmap.map(1.0), cmap.map(2.0));
        assert_eq!(cmap.map(f64::NAN), cmap.map(0.0));
        assert_ne!(cmap.map(0.0), cmap.map(1.0));
        let ramp: BTreeSet<[u8; 4]> = (0..=255).map(|i| cmap.map(f64::from(i) / 255.0)).collect();
        assert!(ramp.len() > 200, "{} has {} colors", cmap.id(), ramp.len());
        assert!(ramp.iter().all(|c| c[3] == 255));
    }
    assert_eq!(Colormap::Viridis.map(0.0), [68, 1, 84, 255]);
    assert_eq!(Colormap::Viridis.map(1.0), [253, 231, 37, 255]);
    assert_eq!(Colormap::Inferno.map(0.0), [0, 0, 4, 255]);
    assert_eq!(Colormap::CoolWarm.map(0.5), [221, 221, 221, 255]);
    // Midway between two stops is the rounded average.
    assert_eq!(Colormap::Viridis.map(1.0 / 16.0), [70, 23, 103, 255]);
}

#[test]
fn invalid_parameters_fail_closed_without_publishing() {
    let ok_probe = [probe("p", 0.5, 0.5)];
    let rejected: Vec<(&str, FieldStudyKind, Vec<FieldProbe>, &str)> = vec![
        (
            "cfd grid_n=0",
            FieldStudyKind::CfdCavity {
                grid_n: 0,
                reynolds: 100.0,
                steps: 10,
            },
            ok_probe.to_vec(),
            "grid_n",
        ),
        (
            "cfd grid_n too large",
            FieldStudyKind::CfdCavity {
                grid_n: CFD_MAX_GRID + 1,
                reynolds: 100.0,
                steps: 10,
            },
            ok_probe.to_vec(),
            "grid_n",
        ),
        (
            "cfd NaN reynolds",
            FieldStudyKind::CfdCavity {
                grid_n: 16,
                reynolds: f64::NAN,
                steps: 10,
            },
            ok_probe.to_vec(),
            "reynolds",
        ),
        (
            "cfd infinite reynolds",
            FieldStudyKind::CfdCavity {
                grid_n: 16,
                reynolds: f64::INFINITY,
                steps: 10,
            },
            ok_probe.to_vec(),
            "reynolds",
        ),
        (
            "cfd negative reynolds",
            FieldStudyKind::CfdCavity {
                grid_n: 16,
                reynolds: -5.0,
                steps: 10,
            },
            ok_probe.to_vec(),
            "reynolds",
        ),
        (
            "cfd zero steps",
            FieldStudyKind::CfdCavity {
                grid_n: 16,
                reynolds: 100.0,
                steps: 0,
            },
            ok_probe.to_vec(),
            "steps",
        ),
        (
            "thermal grid_n=0",
            FieldStudyKind::ThermalElastic {
                grid_n: 0,
                hot_temp_k: 400.0,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            ok_probe.to_vec(),
            "grid_n",
        ),
        (
            "thermal grid_n too large",
            FieldStudyKind::ThermalElastic {
                grid_n: THERMAL_MAX_GRID + 1,
                hot_temp_k: 400.0,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            ok_probe.to_vec(),
            "grid_n",
        ),
        (
            "thermal hot == cold",
            FieldStudyKind::ThermalElastic {
                grid_n: 4,
                hot_temp_k: 300.0,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            ok_probe.to_vec(),
            "must exceed",
        ),
        (
            "thermal hot < cold",
            FieldStudyKind::ThermalElastic {
                grid_n: 4,
                hot_temp_k: 250.0,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            ok_probe.to_vec(),
            "must exceed",
        ),
        (
            "thermal NaN hot",
            FieldStudyKind::ThermalElastic {
                grid_n: 4,
                hot_temp_k: f64::NAN,
                cold_temp_k: 300.0,
                slice_z: 0.5,
            },
            ok_probe.to_vec(),
            "hot_temp_k",
        ),
        (
            "thermal slice_z above 1",
            FieldStudyKind::ThermalElastic {
                grid_n: 4,
                hot_temp_k: 400.0,
                cold_temp_k: 300.0,
                slice_z: 1.01,
            },
            ok_probe.to_vec(),
            "slice_z",
        ),
        (
            "thermal NaN slice_z",
            FieldStudyKind::ThermalElastic {
                grid_n: 4,
                hot_temp_k: 400.0,
                cold_temp_k: 300.0,
                slice_z: f64::NAN,
            },
            ok_probe.to_vec(),
            "slice_z",
        ),
        (
            "probe u < 0",
            cfd_kind(),
            vec![probe("p", -0.01, 0.5)],
            "u=",
        ),
        ("probe u > 1", cfd_kind(), vec![probe("p", 1.5, 0.5)], "u="),
        (
            "probe v > 1",
            thermal_kind(),
            vec![probe("p", 0.5, 1.0001)],
            "v=",
        ),
        (
            "probe v NaN",
            thermal_kind(),
            vec![probe("p", 0.5, f64::NAN)],
            "v=",
        ),
        (
            "duplicate probe labels",
            cfd_kind(),
            vec![probe("p", 0.1, 0.1), probe("p", 0.2, 0.2)],
            "duplicate",
        ),
        (
            "probe label with comma",
            cfd_kind(),
            vec![probe("a,b", 0.1, 0.1)],
            "label",
        ),
        (
            "empty probe label",
            cfd_kind(),
            vec![probe("", 0.1, 0.1)],
            "label",
        ),
    ];

    let mut db = AssetDb::new();
    for (case, kind, probes, needle) in &rejected {
        let err = run_field_study("bad", kind, Colormap::Viridis, probes, &mut db).expect_err(case);
        assert!(
            err.contains(needle),
            "{case}: error '{err}' lacks '{needle}'"
        );
        assert!(kind.validate().is_err() || !probes.is_empty(), "{case}");
    }
    for bad_name in [
        "",
        "../escape",
        "a/b",
        "has space",
        ".hidden",
        &"x".repeat(65),
    ] {
        let err = run_field_study(bad_name, &cfd_kind(), Colormap::Viridis, &ok_probe, &mut db)
            .expect_err(bad_name);
        assert!(err.contains("study name"), "{bad_name}: {err}");
    }
    assert_eq!(db.asset_count(), 0, "rejected studies must publish nothing");
}
