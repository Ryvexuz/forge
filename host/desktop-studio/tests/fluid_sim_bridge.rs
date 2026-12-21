//! IW8-B: Fluid Sim <-> CFD / Render / MediaIO / AssetDb Bridge integration tests.
//!
//! Exercises all four `fluids` simulation modes (`SmokeSim`, `FireSim`,
//! `FlipSim`, `SphSim`), 3D `fluids::diagnostics::field_stats`, coupled 2D
//! `cfd` flow diagnostics and dimensionless correlations, orthographic
//! `fluids::volume::render_volume_ppm` / `decode_ppm_p6`, `mediaio` PNG
//! encoding, deterministic metrics/manifest JSON with SHA-256 checksums,
//! `AssetDb` registration with dependency edges, rollback semantics, and
//! fail-closed rejection of invalid specs, non-finite inputs, out-of-bounds
//! grids, path traversal, and symlinks.

#[path = "../src/fluid_sim_bridge.rs"]
mod fluid_sim_bridge;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use fluid_sim_bridge::{
    FLUID_SIM_SCHEMA, FluidPhysicalProps, FluidSimBridgeError, FluidSimBridgeReport,
    FluidSimBridgeSpec, FluidSimMode, MAX_CFD_STEPS, MAX_GRID_DIM, MAX_NAME_LEN, MAX_PREVIEW_DIM,
    MAX_STEPS, MIN_GRID_DIM, MIN_PREVIEW_DIM, ModeSummary, ROLES, URI_PREFIX, VolumePreviewSpec,
    bridge_uri_prefix, run_fluid_sim_bridge, validate_bridge_name, validate_out_dir,
};
use fluids::volume::decode_ppm_p6;
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let n = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("forge-iw8b-fluid-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn run_ok(spec: &FluidSimBridgeSpec, dir: &Path, db: &mut AssetDb) -> FluidSimBridgeReport {
    match run_fluid_sim_bridge(spec, dir, db) {
        Ok(report) => report,
        Err(err) => panic!("fluid_sim_bridge run failed for {}: {err}", spec.name),
    }
}

fn expect_rejected(spec: &FluidSimBridgeSpec) -> FluidSimBridgeError {
    let dir = scratch("reject");
    let mut db = AssetDb::new();
    let err = run_fluid_sim_bridge(spec, &dir, &mut db).expect_err("invalid spec must fail closed");
    assert_eq!(db.asset_count(), 0, "rejected run must not modify AssetDb");
    assert_eq!(
        std::fs::read_dir(&dir).expect("read scratch dir").count(),
        0,
        "rejected run must not create files"
    );
    let _ = std::fs::remove_dir_all(&dir);
    err
}

fn expect_invalid_spec(spec: &FluidSimBridgeSpec, needle: &str) {
    match expect_rejected(spec) {
        FluidSimBridgeError::InvalidSpec(msg) => {
            assert!(
                msg.contains(needle),
                "expected InvalidSpec containing {needle:?}, got {msg:?}"
            );
        }
        other => panic!("expected InvalidSpec({needle:?}), got {other:?}"),
    }
}

fn verify_common_artifacts(
    spec: &FluidSimBridgeSpec,
    dir: &Path,
    db: &AssetDb,
    report: &FluidSimBridgeReport,
) {
    assert_eq!(report.schema, FLUID_SIM_SCHEMA);
    assert_eq!(report.name, spec.name);
    assert_eq!(report.mode, spec.mode.id());
    assert_eq!(report.out_dir, dir.join(&spec.name));
    assert_eq!(report.steps_executed, spec.steps);
    assert!(report.sim_time_s > 0.0 && report.sim_time_s.is_finite());

    let roles: Vec<&str> = report.artifacts.iter().map(|a| a.role).collect();
    assert_eq!(roles, ROLES);

    let expected_kinds = [
        AssetKind::Texture,
        AssetKind::Texture,
        AssetKind::Generic,
        AssetKind::Generic,
    ];
    let prefix = bridge_uri_prefix(&spec.name);
    assert_eq!(prefix, format!("{URI_PREFIX}/{}", spec.name));

    for (artifact, expected_kind) in report.artifacts.iter().zip(expected_kinds.iter()) {
        assert_eq!(artifact.kind, *expected_kind);
        assert_eq!(artifact.uri, format!("{prefix}/{}", artifact.file));
        assert_eq!(artifact.path, report.out_dir.join(artifact.file));
        assert!(artifact.byte_len > 0);

        let disk_bytes = std::fs::read(&artifact.path)
            .unwrap_or_else(|e| panic!("read {}: {e}", artifact.path.display()));
        assert_eq!(disk_bytes.len(), artifact.byte_len);
        assert_eq!(sha256_hex(&disk_bytes), artifact.sha256);

        let rec = db
            .get_by_uri(&artifact.uri)
            .unwrap_or_else(|| panic!("missing AssetDb record for {}", artifact.uri));
        assert_eq!(rec.id, artifact.asset_id);
        assert_eq!(rec.kind, *expected_kind);
        assert_eq!(rec.payload.as_slice(), disk_bytes.as_slice());
        assert_eq!(
            rec.metadata.get("bridge").map(String::as_str),
            Some("fluid_sim_bridge")
        );
        assert_eq!(
            rec.metadata.get("schema").map(String::as_str),
            Some(FLUID_SIM_SCHEMA)
        );
        assert_eq!(
            rec.metadata.get("mode").map(String::as_str),
            Some(spec.mode.id())
        );
        assert_eq!(
            rec.metadata.get("sha256").map(String::as_str),
            Some(artifact.sha256.as_str())
        );
    }

    // Verify AssetDb dependency graph edges.
    let vol_id = report.artifact("volume_ppm").unwrap().asset_id;
    let png_id = report.artifact("preview_png").unwrap().asset_id;
    let metrics_id = report.artifact("metrics_json").unwrap().asset_id;
    let manifest_id = report.artifact("manifest").unwrap().asset_id;

    assert_eq!(db.dependencies(vol_id), Vec::<asset_db::AssetId>::new());
    assert_eq!(db.dependencies(png_id), vec![vol_id]);
    assert_eq!(db.dependencies(metrics_id), vec![vol_id]);
    let manifest_deps: BTreeSet<_> = db.dependencies(manifest_id).into_iter().collect();
    assert_eq!(manifest_deps, BTreeSet::from([vol_id, png_id, metrics_id]));

    // Verify PPM round-trip & left-panel pixel match with decoded PNG.
    let ppm_bytes = std::fs::read(&report.artifact("volume_ppm").unwrap().path).unwrap();
    let decoded_ppm = decode_ppm_p6(&ppm_bytes).expect("valid P6 PPM");
    assert_eq!(decoded_ppm.width, (spec.preview.width / 2) as usize);
    assert_eq!(decoded_ppm.height, spec.preview.height as usize);
    assert_eq!(report.volume_render.ppm_width, decoded_ppm.width);
    assert_eq!(report.volume_render.ppm_height, decoded_ppm.height);

    let png_bytes = std::fs::read(&report.artifact("preview_png").unwrap().path).unwrap();
    let decoded_png = decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).expect("valid PNG");
    assert_eq!(decoded_png.width, spec.preview.width);
    assert_eq!(decoded_png.height, spec.preview.height);
    assert_eq!(decoded_png.bit_depth, 8);
    assert_eq!(decoded_png.color_type, PngColorType::Rgba);

    let total_w = spec.preview.width as usize;
    let panel_w = decoded_ppm.width;
    for y in 0..decoded_ppm.height {
        for x in 0..panel_w {
            let p_idx = (y * panel_w + x) * 3;
            let q_idx = (y * total_w + x) * 4;
            assert_eq!(
                &decoded_png.data[q_idx..q_idx + 3],
                &decoded_ppm.pixels[p_idx..p_idx + 3],
                "left PNG panel pixel ({x}, {y}) must match decoded volume PPM"
            );
            assert_eq!(decoded_png.data[q_idx + 3], 255);
        }
    }

    // Verify canonical metrics JSON parses cleanly and matches core fields.
    let metrics_val = parse_json(&report.metrics_json).expect("metrics JSON parses");
    let metrics_obj = match metrics_val {
        JsonValue::Object(map) => map,
        other => panic!("expected metrics JSON object, got {other:?}"),
    };
    assert_eq!(
        metrics_obj.get("schema"),
        Some(&JsonValue::String(FLUID_SIM_SCHEMA.to_owned()))
    );
    assert_eq!(
        metrics_obj.get("mode"),
        Some(&JsonValue::String(spec.mode.id().to_owned()))
    );

    // Verify manifest JSON lists every non-manifest artifact with exact SHA-256 and byte length.
    let manifest_val = parse_json(&report.manifest_json).expect("manifest JSON parses");
    let manifest_obj = match manifest_val {
        JsonValue::Object(map) => map,
        other => panic!("expected manifest JSON object, got {other:?}"),
    };
    assert_eq!(
        manifest_obj.get("schema"),
        Some(&JsonValue::String(FLUID_SIM_SCHEMA.to_owned()))
    );
    let artifacts_map = match manifest_obj.get("artifacts") {
        Some(JsonValue::Object(m)) => m,
        other => panic!("expected artifacts object in manifest, got {other:?}"),
    };
    for artifact in report.artifacts.iter().filter(|a| a.role != "manifest") {
        let entry = match artifacts_map.get(artifact.role) {
            Some(JsonValue::Object(m)) => m,
            other => panic!("missing manifest entry for {}: {other:?}", artifact.role),
        };
        assert_eq!(
            entry.get("sha256"),
            Some(&JsonValue::String(artifact.sha256.clone()))
        );
        assert_eq!(
            entry.get("bytes"),
            Some(&JsonValue::Int(artifact.byte_len as i64))
        );
        assert_eq!(
            entry.get("uri"),
            Some(&JsonValue::String(artifact.uri.clone()))
        );
    }
}

// ------------------------------------------------------------- happy paths

#[test]
fn smoke_plume_happy_path_and_invariants() {
    let dir = scratch("smoke-happy");
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::smoke_plume("plume_alpha");
    let report = run_ok(&spec, &dir, &mut db);

    verify_common_artifacts(&spec, &dir, &db, &report);

    match &report.mode_summary {
        ModeSummary::Smoke {
            initial_total_density,
            final_total_density,
            initial_centroid_y,
            final_centroid_y,
            peak_density,
            min_temperature_k,
            peak_temperature_k,
            final_projection,
            ..
        } => {
            assert!(*initial_total_density > 0.0);
            assert!(*final_total_density > 0.0);
            assert!(
                *final_centroid_y > *initial_centroid_y,
                "buoyant smoke plume centroid should rise: init={initial_centroid_y}, final={final_centroid_y}"
            );
            assert!(*peak_density > 0.0);
            assert!(*peak_temperature_k > *min_temperature_k);
            assert!(final_projection.dt_div_rms < 1e-4);
        }
        other => panic!("expected Smoke summary, got {other:?}"),
    }

    // 3D velocity field diagnostics invariants.
    assert!(report.field_stats.max_speed > 0.0);
    assert!(report.field_stats.kinetic_energy > 0.0);
    assert!(report.field_stats.max_vorticity > 0.0);
    assert!(report.field_stats.enstrophy > 0.0);
    assert!(report.field_stats.cfl > 0.0);

    // Coupled 2D Boussinesq CFD cross-check invariants.
    let cfd = &report.cfd_cross_check;
    assert_eq!(cfd.coupled_kind, "boussinesq_natural_convection");
    assert_eq!(cfd.steps_executed, spec.cfd_steps);
    assert!(cfd.max_divergence < 1e-6);
    assert!(cfd.kinetic_energy_per_m > 0.0);
    assert!(cfd.max_vorticity > 0.0);
    let (nu_hot, nu_cold, nu_mean) = cfd.wall_nusselt.expect("buoyant wall Nusselt summary");
    assert!(nu_hot > 0.0 && nu_cold > 0.0 && nu_mean > 0.0);

    // Dimensionless identities.
    let d = &cfd.dimensionless;
    assert!(d.reynolds > 0.0);
    assert!(d.prandtl > 0.0);
    assert!((d.peclet - d.reynolds * d.prandtl).abs() <= 1e-9 * d.peclet.max(1.0));
    assert!(d.grashof > 0.0);
    assert!((d.rayleigh - d.grashof * d.prandtl).abs() <= 1e-9 * d.rayleigh.max(1.0));

    // Volume render must see the smoke plume.
    assert!(report.volume_render.non_background_pixels > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fire_plume_happy_path_combustion_and_emission() {
    let dir = scratch("fire-happy");
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::fire_plume("campfire_01");
    let report = run_ok(&spec, &dir, &mut db);

    verify_common_artifacts(&spec, &dir, &db, &report);

    match &report.mode_summary {
        ModeSummary::Fire {
            initial_total_fuel,
            final_total_fuel,
            total_fuel_consumed,
            final_total_soot_density,
            peak_temperature_k,
            final_projection,
            ..
        } => {
            assert!(*initial_total_fuel > 0.0);
            assert!(
                *total_fuel_consumed > 0.0,
                "fire above ignition temp must consume fuel"
            );
            assert!(
                *final_total_fuel < *initial_total_fuel,
                "remaining fuel must drop after combustion"
            );
            assert!(
                *final_total_soot_density > 0.0,
                "combustion must generate soot density"
            );
            assert!(
                *peak_temperature_k > 750.0,
                "heat release should raise peak temperature above initial 750 K (got {peak_temperature_k})"
            );
            assert!(final_projection.dt_div_rms < 1e-4);
        }
        other => panic!("expected Fire summary, got {other:?}"),
    }

    assert!(report.volume_render.non_background_pixels > 0);
    assert!(report.cfd_cross_check.wall_nusselt.is_some());

    // Compare against zero-emission render: thermal emission should brighten the volume render.
    let mut no_emit_spec = FluidSimBridgeSpec::fire_plume("campfire_no_emit");
    no_emit_spec.preview.emission_scale = 0.0;
    let no_emit = run_ok(&no_emit_spec, &dir, &mut db);
    assert!(
        report.volume_render.mean_luma > no_emit.volume_render.mean_luma,
        "thermal emission should increase volume render luminance ({} vs {})",
        report.volume_render.mean_luma,
        no_emit.volume_render.mean_luma
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flip_dam_break_happy_path_volume_conservation_and_cfd_crosscheck() {
    let dir = scratch("flip-happy");
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::flip_dam_break("dam_flip");
    let report = run_ok(&spec, &dir, &mut db);

    verify_common_artifacts(&spec, &dir, &db, &report);

    match &report.mode_summary {
        ModeSummary::Flip {
            particle_count,
            total_substeps,
            initial_occupied_volume,
            final_occupied_volume,
            front_x,
            mid_column_height,
            ..
        } => {
            assert!(*particle_count > 0);
            assert!(*total_substeps >= spec.steps);
            assert!(*initial_occupied_volume > 0.0);
            let rel_vol_err = (*final_occupied_volume - *initial_occupied_volume).abs()
                / *initial_occupied_volume;
            assert!(
                rel_vol_err < 1e-6,
                "FLIP reconstructed occupied volume should be conserved (rel_err={rel_vol_err})"
            );
            assert!(*front_x > 0.30);
            assert!(*mid_column_height > 0.0);
        }
        other => panic!("expected Flip summary, got {other:?}"),
    }

    assert_eq!(report.cfd_cross_check.coupled_kind, "laminar_shear_cavity");
    assert!(report.cfd_cross_check.max_divergence < 1e-6);
    assert!(report.cfd_cross_check.kinetic_energy_per_m > 0.0);
    assert!(report.cfd_cross_check.max_vorticity > 0.0);
    assert!(report.cfd_cross_check.wall_nusselt.is_none());
    assert!(report.volume_render.non_background_pixels > 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sph_dam_break_happy_path_mass_and_continuity() {
    let dir = scratch("sph-happy");
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::sph_dam_break("dam_sph");
    let report = run_ok(&spec, &dir, &mut db);

    verify_common_artifacts(&spec, &dir, &db, &report);

    match &report.mode_summary {
        ModeSummary::Sph {
            particle_count,
            total_substeps,
            initial_continuity,
            final_continuity,
            front_x,
            mid_column_height,
        } => {
            assert!(*particle_count > 0);
            assert!(*total_substeps >= spec.steps);
            let mass_err = (final_continuity.total_mass - initial_continuity.total_mass).abs();
            assert!(mass_err <= 1e-12, "SPH total mass must be conserved");
            assert!(
                (final_continuity.mean_rho_ratio - 1.0).abs() < 0.05,
                "SPH mean density ratio should stay near 1.0 (got {})",
                final_continuity.mean_rho_ratio
            );
            assert!(final_continuity.effective_volume > 0.0);
            assert!(final_continuity.velocity_divergence_rms.is_finite());
            assert!(*front_x > 0.30);
            assert!(*mid_column_height > 0.0);
        }
        other => panic!("expected Sph summary, got {other:?}"),
    }

    assert!(report.field_stats.max_speed > 0.0);
    assert!(report.cfd_cross_check.max_divergence < 1e-6);
    assert!(report.volume_render.non_background_pixels > 0);

    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------- deterministic replay

#[test]
fn deterministic_repeatability_across_all_modes() {
    let specs = [
        FluidSimBridgeSpec::smoke_plume("det_smoke"),
        FluidSimBridgeSpec::fire_plume("det_fire"),
        FluidSimBridgeSpec::flip_dam_break("det_flip"),
        FluidSimBridgeSpec::sph_dam_break("det_sph"),
    ];

    for spec in &specs {
        let dir_a = scratch(&format!("det-a-{}", spec.mode.id()));
        let dir_b = scratch(&format!("det-b-{}", spec.mode.id()));
        let mut db_a = AssetDb::new();
        let mut db_b = AssetDb::new();

        let rep_a = run_ok(spec, &dir_a, &mut db_a);
        let rep_b = run_ok(spec, &dir_b, &mut db_b);

        assert_eq!(rep_a.field_stats, rep_b.field_stats);
        assert_eq!(rep_a.cfd_cross_check, rep_b.cfd_cross_check);
        assert_eq!(rep_a.volume_render, rep_b.volume_render);
        assert_eq!(rep_a.metrics_json, rep_b.metrics_json);
        assert_eq!(rep_a.manifest_json, rep_b.manifest_json);

        for (a, b) in rep_a.artifacts.iter().zip(rep_b.artifacts.iter()) {
            assert_eq!(a.role, b.role);
            assert_eq!(
                a.sha256,
                b.sha256,
                "{} sha256 drift in {}",
                a.role,
                spec.mode.id()
            );
            assert_eq!(a.byte_len, b.byte_len);
            let bytes_a = std::fs::read(&a.path).unwrap();
            let bytes_b = std::fs::read(&b.path).unwrap();
            assert_eq!(
                bytes_a,
                bytes_b,
                "{} bytes drift in {}",
                a.role,
                spec.mode.id()
            );
        }

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}

#[test]
fn rerun_over_existing_job_dir_updates_atomically_and_tracks_db_versions() {
    let dir = scratch("rerun");
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::smoke_plume("repeatable_run");

    // Identical re-run is idempotent: same SHA-256, version remains 1.
    let r1 = run_ok(&spec, &dir, &mut db);
    let r2 = run_ok(&spec, &dir, &mut db);

    assert_eq!(db.asset_count(), ROLES.len());
    for (a1, a2) in r1.artifacts.iter().zip(r2.artifacts.iter()) {
        assert_eq!(a1.sha256, a2.sha256);
        let rec = db.get_by_uri(&a2.uri).unwrap();
        assert_eq!(
            rec.version, 1,
            "byte-identical republish must keep AssetDb version at 1"
        );
    }

    // Modified re-run atomically replaces every artifact and bumps every AssetDb version to 2.
    let mut spec_updated = spec.clone();
    spec_updated.steps += 3;
    let r3 = run_ok(&spec_updated, &dir, &mut db);
    assert_eq!(db.asset_count(), ROLES.len());
    for (a1, a3) in r1.artifacts.iter().zip(r3.artifacts.iter()) {
        assert_ne!(
            a1.sha256, a3.sha256,
            "modified simulation must update {} digest",
            a3.role
        );
        let rec = db.get_by_uri(&a3.uri).unwrap();
        assert_eq!(
            rec.version, 2,
            "changed republish must bump {} version to 2",
            a3.role
        );
        let disk_bytes = std::fs::read(&a3.path).unwrap();
        assert_eq!(sha256_hex(&disk_bytes), a3.sha256);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn volume_render_extinction_and_composite_panel_invariants() {
    let dir = scratch("vol-invariants");
    let mut db = AssetDb::new();

    let mut low_sigma = FluidSimBridgeSpec::smoke_plume("sigma_low");
    low_sigma.preview.sigma = 0.5;
    let rep_low = run_ok(&low_sigma, &dir, &mut db);

    let mut high_sigma = FluidSimBridgeSpec::smoke_plume("sigma_high");
    high_sigma.preview.sigma = 12.0;
    let rep_high = run_ok(&high_sigma, &dir, &mut db);

    assert!(
        rep_high.volume_render.mean_luma > rep_low.volume_render.mean_luma,
        "higher extinction sigma with bright scatter_color should raise mean luminance ({} vs {})",
        rep_high.volume_render.mean_luma,
        rep_low.volume_render.mean_luma
    );

    // Inspect decoded PNG right half (CFD speed top, CFD vorticity bottom, 1px dividers).
    let png_bytes = std::fs::read(&rep_high.artifact("preview_png").unwrap().path).unwrap();
    let decoded = decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).unwrap();
    let w = decoded.width as usize;
    let h = decoded.height as usize;
    let panel_w = w / 2;
    let half_h = h / 2;

    // Vertical divider at x = panel_w and horizontal divider at y = half_h on right half.
    for y in 0..h {
        let idx = (y * w + panel_w) * 4;
        assert_eq!(&decoded.data[idx..idx + 4], &[72, 78, 90, 255]);
    }
    for x in panel_w..w {
        let idx = (half_h * w + x) * 4;
        assert_eq!(&decoded.data[idx..idx + 4], &[72, 78, 90, 255]);
    }

    // Both CFD subpanels must contain multiple distinct RGB colors (non-flat heatmap).
    let mut top_colors = BTreeSet::new();
    for y in 0..half_h {
        for x in (panel_w + 1)..w {
            let idx = (y * w + x) * 4;
            top_colors.insert([
                decoded.data[idx],
                decoded.data[idx + 1],
                decoded.data[idx + 2],
            ]);
        }
    }
    let mut bot_colors = BTreeSet::new();
    for y in (half_h + 1)..h {
        for x in (panel_w + 1)..w {
            let idx = (y * w + x) * 4;
            bot_colors.insert([
                decoded.data[idx],
                decoded.data[idx + 1],
                decoded.data[idx + 2],
            ]);
        }
    }
    assert!(
        top_colors.len() > 4,
        "CFD speed heatmap should have gradient colors"
    );
    assert!(
        bot_colors.len() > 4,
        "CFD vorticity heatmap should have gradient colors"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// -------------------------------------------------- fail-closed validation

#[test]
fn rejects_invalid_bridge_names_and_reserved_device_names() {
    let long_name = "a".repeat(MAX_NAME_LEN + 1);
    let bad_names: [&str; 12] = [
        "",
        &long_name,
        "../escape",
        "nested/path",
        "win\\path",
        "-leading_dash",
        "has.dot",
        "has space",
        "ctrl\nchar",
        "CON",
        "nul",
        "lpt9",
    ];

    for bad in bad_names {
        assert!(
            matches!(
                validate_bridge_name(bad),
                Err(FluidSimBridgeError::InvalidName(_))
            ),
            "expected InvalidName for {bad:?}"
        );
        let spec = FluidSimBridgeSpec::smoke_plume(bad);
        assert!(
            matches!(expect_rejected(&spec), FluidSimBridgeError::InvalidName(_)),
            "bridge must reject name {bad:?}"
        );
    }
}

#[test]
fn rejects_nan_and_infinite_spec_fields() {
    for bad_val in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::MIN_POSITIVE * 0.5,
    ] {
        let mut s = FluidSimBridgeSpec::smoke_plume("bad_dt");
        s.dt = bad_val;
        expect_invalid_spec(&s, "dt");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_spacing");
        if let FluidSimMode::SmokePlume { spacing, .. } = &mut s.mode {
            *spacing = bad_val;
        }
        expect_invalid_spec(&s, "spacing");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_temp");
        if let FluidSimMode::SmokePlume { source_temp_k, .. } = &mut s.mode {
            *source_temp_k = bad_val;
        }
        expect_invalid_spec(&s, "source_temp_k");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_center");
        if let FluidSimMode::SmokePlume {
            source_center_norm, ..
        } = &mut s.mode
        {
            source_center_norm[1] = bad_val;
        }
        expect_invalid_spec(&s, "source_center_norm");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_props");
        s.props.dynamic_viscosity = bad_val;
        expect_invalid_spec(&s, "dynamic_viscosity");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_sigma");
        s.preview.sigma = bad_val;
        expect_invalid_spec(&s, "sigma");

        let mut s = FluidSimBridgeSpec::smoke_plume("bad_scatter");
        s.preview.scatter_color[2] = bad_val;
        expect_invalid_spec(&s, "scatter_color");

        let mut s = FluidSimBridgeSpec::sph_dam_break("bad_sound");
        if let FluidSimMode::SphDamBreak { sound_speed, .. } = &mut s.mode {
            *sound_speed = bad_val;
        }
        expect_invalid_spec(&s, "sound_speed");
    }
}

#[test]
fn rejects_out_of_bounds_grids_steps_and_preview_dims() {
    // Grid below minimum.
    let mut s = FluidSimBridgeSpec::smoke_plume("small_grid");
    if let FluidSimMode::SmokePlume { dims, .. } = &mut s.mode {
        *dims = [MIN_GRID_DIM - 1, 8, 8];
    }
    expect_invalid_spec(&s, "grid nx");

    // Grid above maximum axis dim.
    let mut s = FluidSimBridgeSpec::smoke_plume("huge_axis");
    if let FluidSimMode::SmokePlume { dims, .. } = &mut s.mode {
        *dims = [MAX_GRID_DIM + 1, 8, 8];
    }
    expect_invalid_spec(&s, "grid nx");

    // Grid exceeding total cell cap (40^3 = 64,000 > MAX_TOTAL_CELLS = 32,768).
    let mut s = FluidSimBridgeSpec::smoke_plume("too_many_cells");
    if let FluidSimMode::SmokePlume { dims, .. } = &mut s.mode {
        *dims = [40, 40, 40];
    }
    expect_invalid_spec(&s, "total cells");

    // Steps out of bounds.
    let mut s = FluidSimBridgeSpec::smoke_plume("zero_steps");
    s.steps = 0;
    expect_invalid_spec(&s, "steps");

    let mut s = FluidSimBridgeSpec::smoke_plume("too_many_steps");
    s.steps = MAX_STEPS + 1;
    expect_invalid_spec(&s, "steps");

    // CFD steps out of bounds.
    let mut s = FluidSimBridgeSpec::smoke_plume("zero_cfd_steps");
    s.cfd_steps = 0;
    expect_invalid_spec(&s, "cfd_steps");

    let mut s = FluidSimBridgeSpec::smoke_plume("too_many_cfd_steps");
    s.cfd_steps = MAX_CFD_STEPS + 1;
    expect_invalid_spec(&s, "cfd_steps");

    // Preview width odd, too narrow, or too wide; height too small.
    let mut s = FluidSimBridgeSpec::smoke_plume("odd_width");
    s.preview.width = 65;
    expect_invalid_spec(&s, "preview width");

    let mut s = FluidSimBridgeSpec::smoke_plume("narrow_width");
    s.preview.width = MIN_PREVIEW_DIM;
    expect_invalid_spec(&s, "preview width");

    let mut s = FluidSimBridgeSpec::smoke_plume("huge_width");
    s.preview.width = MAX_PREVIEW_DIM + 2;
    expect_invalid_spec(&s, "preview width");

    let mut s = FluidSimBridgeSpec::smoke_plume("short_height");
    s.preview.height = MIN_PREVIEW_DIM - 1;
    expect_invalid_spec(&s, "preview height");

    // Physical inconsistencies.
    let mut s = FluidSimBridgeSpec::fire_plume("cold_ignition");
    if let FluidSimMode::FirePlume {
        ambient_temp_k,
        ignition_temp_k,
        ..
    } = &mut s.mode
    {
        *ignition_temp_k = *ambient_temp_k - 10.0;
    }
    expect_invalid_spec(&s, "ignition_temp_k");

    let mut s = FluidSimBridgeSpec::flip_dam_break("bad_col");
    if let FluidSimMode::FlipDamBreak { column_frac, .. } = &mut s.mode {
        *column_frac = [0.05, 0.5];
    }
    expect_invalid_spec(&s, "column_frac");

    let mut s = FluidSimBridgeSpec::smoke_plume("zero_props");
    s.props = FluidPhysicalProps {
        reference_density: 0.0,
        ..FluidPhysicalProps::air()
    };
    expect_invalid_spec(&s, "reference_density");

    let mut s = FluidSimBridgeSpec::smoke_plume("bad_preview_step");
    s.preview = VolumePreviewSpec {
        step_size_ratio: 0.01,
        ..VolumePreviewSpec::default()
    };
    expect_invalid_spec(&s, "step_size_ratio");
}

#[test]
fn rejects_path_traversal_and_unsafe_out_dir_with_db_rollback() {
    let dir = scratch("traversal");
    let mut db = AssetDb::new();
    let baseline_spec = FluidSimBridgeSpec::smoke_plume("baseline");
    let baseline = run_ok(&baseline_spec, &dir, &mut db);
    let baseline_count = db.asset_count();

    // Parent-dir traversal in out_dir.
    let bad_dir = dir.join("sub").join("..").join("escape");
    assert!(matches!(
        validate_out_dir(&bad_dir),
        Err(FluidSimBridgeError::InvalidOutputDir(_))
    ));
    let spec2 = FluidSimBridgeSpec::smoke_plume("escaped_run");
    let err = run_fluid_sim_bridge(&spec2, &bad_dir, &mut db)
        .expect_err("path traversal out_dir must fail");
    assert!(matches!(err, FluidSimBridgeError::InvalidOutputDir(_)));
    assert_eq!(db.asset_count(), baseline_count);
    assert!(
        db.get_by_uri(&format!(
            "{}/fluid_manifest.json",
            bridge_uri_prefix("escaped_run")
        ))
        .is_none()
    );

    // Empty out_dir and control-character out_dir.
    assert!(matches!(
        run_fluid_sim_bridge(&spec2, Path::new(""), &mut db),
        Err(FluidSimBridgeError::InvalidOutputDir(_))
    ));
    let ctrl_dir = dir.join("bad\ndir");
    assert!(matches!(
        run_fluid_sim_bridge(&spec2, &ctrl_dir, &mut db),
        Err(FluidSimBridgeError::InvalidOutputDir(_))
    ));

    // Existing regular file where out_dir is expected -> I/O error + AssetDb rollback.
    let blocking_file = dir.join("not_a_dir");
    std::fs::write(&blocking_file, b"blocker").unwrap();
    let err = run_fluid_sim_bridge(&spec2, &blocking_file, &mut db)
        .expect_err("regular file as out_dir must fail");
    assert!(matches!(err, FluidSimBridgeError::Io { .. }));
    assert_eq!(db.asset_count(), baseline_count);
    for a in &baseline.artifacts {
        let rec = db.get_by_uri(&a.uri).expect("baseline record preserved");
        assert_eq!(rec.version, 1);
        assert_eq!(sha256_hex(&rec.payload), a.sha256);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_at_out_dir_ancestor_job_dir_and_target_file_with_rollback() {
    use std::os::unix::fs::symlink;

    let root = scratch("symlinks");
    let real_target = root.join("real_target");
    std::fs::create_dir_all(&real_target).unwrap();

    // 1. out_dir itself is a symlink.
    let sym_out = root.join("sym_out");
    symlink(&real_target, &sym_out).unwrap();
    let mut db = AssetDb::new();
    let spec = FluidSimBridgeSpec::smoke_plume("sym_case_1");
    let err = run_fluid_sim_bridge(&spec, &sym_out, &mut db)
        .expect_err("symlink out_dir must be refused");
    assert!(matches!(err, FluidSimBridgeError::Io { .. }));
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read_dir(&real_target).unwrap().count(), 0);

    // 2. Missing nested out_dir under a symlinked parent.
    let nested_under_sym = sym_out.join("nested_child");
    let err = run_fluid_sim_bridge(&spec, &nested_under_sym, &mut db)
        .expect_err("out_dir under symlink ancestor must be refused");
    assert!(matches!(err, FluidSimBridgeError::Io { .. }));
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read_dir(&real_target).unwrap().count(), 0);

    // 3. job_dir (`out_dir/<name>`) is a symlink.
    let real_out = root.join("real_out");
    std::fs::create_dir_all(&real_out).unwrap();
    let sym_job = real_out.join("sym_job");
    symlink(&real_target, &sym_job).unwrap();
    let spec_job = FluidSimBridgeSpec::smoke_plume("sym_job");
    let err = run_fluid_sim_bridge(&spec_job, &real_out, &mut db)
        .expect_err("symlink job_dir must be refused");
    assert!(matches!(err, FluidSimBridgeError::Io { .. }));
    assert_eq!(db.asset_count(), 0);
    assert_eq!(std::fs::read_dir(&real_target).unwrap().count(), 0);

    // 4. Target artifact file inside an existing job_dir is a symlink -> rollback preserves prior state.
    let spec_ok = FluidSimBridgeSpec::smoke_plume("poisoned_job");
    let first = run_ok(&spec_ok, &real_out, &mut db);
    let prior_manifest_bytes = std::fs::read(&first.artifact("manifest").unwrap().path).unwrap();
    let prior_count = db.asset_count();

    let decoy_file = root.join("decoy.txt");
    std::fs::write(&decoy_file, b"do_not_overwrite").unwrap();
    let png_path = first.artifact("preview_png").unwrap().path.clone();
    std::fs::remove_file(&png_path).unwrap();
    symlink(&decoy_file, &png_path).unwrap();

    let err = run_fluid_sim_bridge(&spec_ok, &real_out, &mut db)
        .expect_err("symlink artifact target must be refused");
    assert!(matches!(err, FluidSimBridgeError::Io { .. }));
    assert_eq!(std::fs::read(&decoy_file).unwrap(), b"do_not_overwrite");
    assert_eq!(
        std::fs::read(&first.artifact("manifest").unwrap().path).unwrap(),
        prior_manifest_bytes
    );
    assert_eq!(db.asset_count(), prior_count);
    for a in &first.artifacts {
        assert_eq!(db.get_by_uri(&a.uri).unwrap().version, 1);
    }

    let _ = std::fs::remove_dir_all(&root);
}
