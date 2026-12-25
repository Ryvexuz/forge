//! IW1-F: CAD -> FEM -> game runtime revision round trip (Roadmap 5.2).
//!
//! A CAD dimension edit advances `geometry_revision`, the FEM re-solve binds
//! to exactly that revision, and the running body picks up the new mass and
//! safety factor. Stale or tampered FEM results are refused, and
//! `mesh_convergence_verified` comes from a real coarse/refined comparison.

use desktop_studio::{
    capability_pipeline::{
        MESH_CONVERGENCE_TOL_PCT, check_cad_fem_mesh, check_fem_mesh, execute_real_fem_solve,
        execute_real_fem_solve_with_spec, verify_fem_export,
    },
    engineering_project::{EngineeringProject, ProfileProject, StudySpec, Support},
    studio_shell::SimStudioState,
};
use foundation::{
    json::{JsonValue as Json, parse_json, to_json_canonical},
    serial::{Envelope, Value, decode_binary, encode_binary},
};
use game_runtime::win32_game::InputState;
use live_link::{
    LiveDocument, MaterialSpec, PlayableLevel,
    level::{LevelEntity, LevelEntityKind},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bs-cad-fem-game-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scene() -> PlayableLevel {
    let mut field = PlayableLevel::new("Assembly bay");
    field.player_spawn = [0., 0., 5.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, field.player_spawn),
        (2, LevelEntityKind::Crystal, [2., 0., -7.]),
    ] {
        field.entities.push(LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    field
}

fn spec(length_mm: f64) -> StudySpec {
    StudySpec {
        dims_mm: [length_mm, 80., 120.],
        material: MaterialSpec::aluminum_6061(),
        load_kn: 0.75,
        support: Support::Cantilever,
    }
}

fn json(bytes: &[u8]) -> BTreeMap<String, Json> {
    parse_json(std::str::from_utf8(bytes).unwrap())
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

fn run_cli(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .arg("--engineering")
        .arg(path)
        .arg("--headless")
        .output()
        .unwrap()
}

/// STEP, FEM export, live part and running body all name one geometry revision
/// and carry the mass and safety factor of `length_mm`.
fn assert_bound(project: &EngineeringProject, length_mm: f64) -> (u64, f64) {
    let rev = project.geometry_revision();
    let part = project.document().verified_part("rail").unwrap();
    assert_eq!(part.geometry_revision, rev);
    let step = std::str::from_utf8(project.step_bytes()).unwrap();
    assert!(step.contains(&format!("-g{rev}-")), "STEP lacks g{rev}");
    assert_eq!(
        part.source.metadata["step_sha256"],
        asset_db::sha256_hex(project.step_bytes())
    );

    let fem = json(project.fem_bytes());
    verify_fem_export(part, project.fem_bytes()).unwrap();
    assert_eq!(fem["geometry_revision"].as_u64(), Some(rev));
    assert_eq!(fem["part_revision"].as_u64(), Some(part.revision));
    // Units and material are carried through the re-solve unchanged.
    assert_eq!(fem["unit"].as_str(), Some("m"));
    assert_eq!(fem["source_unit"].as_str(), Some("mm"));
    let material = MaterialSpec::aluminum_6061();
    assert_eq!(fem["material"].as_str(), Some(material.name.as_str()));
    assert_eq!(
        fem["youngs_modulus_pa"].as_f64(),
        Some(material.youngs_modulus_pa)
    );
    let length_m = fem["dims_m"].as_array().unwrap()[0].as_f64().unwrap();
    assert!((length_m - length_mm / 1e3).abs() < 1e-12, "{length_m}");

    let body = project.level().source();
    assert_eq!(body.part.geometry_revision, rev);
    assert_eq!(body.part.fem_asset, part.fem_asset);
    assert_eq!(project.level().entity().asset_version, part.source.version);
    let mass = length_mm / 1e3 * 0.08 * 0.12 * material.density_kg_m3;
    assert!((body.desc.mass_kg / mass - 1.).abs() < 1e-12);
    assert!((project.level().entity().mass_kg / mass - 1.).abs() < 1e-12);
    let sf = body.desc.fem_safety_factor.unwrap();
    assert_eq!(fem["sf"].as_f64(), Some(sf));
    let peak = fem["max_von_mises_pa"].as_f64().unwrap();
    assert!((sf - material.yield_strength_pa / peak).abs() < 1e-9 * sf);
    (rev, sf)
}

#[test]
fn length_edit_propagates_revision_mass_and_safety_factor_through_save_and_reopen() {
    let dir = Dir::new("e2e");
    let mut project =
        EngineeringProject::new("rail", spec(1000.), &scene(), [0.5, 1.8, 1.25], 12.96).unwrap();
    let (rev0, sf0) = assert_bound(&project, 1000.);
    project.step(&InputState::default()).unwrap();
    let old_fem = project.fem_bytes().to_vec();

    // Edit the CAD length dimension.
    project.revise(spec(1400.)).unwrap();
    let (rev1, sf1) = assert_bound(&project, 1400.);
    assert!(
        rev1 > rev0,
        "geometry_revision must advance: {rev0} -> {rev1}"
    );
    // A longer cantilever under the same tip load is more highly stressed.
    assert!(sf1 < sf0, "safety factor {sf0} -> {sf1}");
    let volume = project
        .part()
        .final_solid()
        .unwrap()
        .mass_properties()
        .unwrap()
        .volume_mm3;
    assert!((volume / (1400. * 80. * 120.) - 1.).abs() < 1e-9);
    // The superseded FEM export is refused against the edited part.
    let part = project.document().verified_part("rail").unwrap();
    let stale = verify_fem_export(part, &old_fem).unwrap_err();
    assert!(stale.contains("geometry_revision"), "{stale}");

    // Save, reopen and replay: the same revision and physics come back.
    let path = dir.file("rail.bs");
    project.save_new(&path).unwrap();
    let mut reopened = EngineeringProject::open(&path).unwrap();
    assert_eq!(assert_bound(&reopened, 1400.), (rev1, sf1));
    assert_eq!(reopened.step_bytes(), project.step_bytes());
    assert_eq!(reopened.fem_bytes(), project.fem_bytes());
    assert_eq!(reopened.spec(), &spec(1400.));
    reopened.step(&InputState::default()).unwrap();

    // The headless CLI replays the saved project and reports the same binding.
    let out = run_cli(&path);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = &project.level().source().desc;
    for field in [
        format!("geometry_revision={rev1}"),
        format!("mass_kg={:?}", body.mass_kg),
        format!("safety_factor={:?}", sf1),
        format!("fem_sha256={}", asset_db::sha256_hex(project.fem_bytes())),
        format!("step_sha256={}", asset_db::sha256_hex(project.step_bytes())),
    ] {
        assert!(stdout.contains(&field), "{stdout} lacks {field}");
    }
}

#[test]
fn cad_study_link_length_edit_rebinds_fem_and_level() {
    let dir = Dir::new("link");
    let one = "bseng 1\npart arm\nplacement 0.5 1.8 1.25\nimpulse 12.96\nrev box 1000 80 120 aluminum 0.75\n";
    let two = format!("{one}rev box 1400 80 120 aluminum 0.75\n");
    let first = ProfileProject::parse(one).unwrap().report().unwrap();
    let path = dir.file("arm.bseng");
    fs::write(&path, &two).unwrap();
    let project = ProfileProject::open(&path).unwrap();
    let report = project.report().unwrap();
    assert!(report.geometry_revision > first.geometry_revision);
    assert_eq!(report.fem_geometry_revision, report.geometry_revision);
    assert_eq!(report.level_geometry_revision, report.geometry_revision);
    let fem = project.document().db.get_by_uri("live://fem/arm").unwrap();
    assert_eq!(
        fem.metadata["geometry_revision"],
        report.geometry_revision.to_string()
    );
    let source = project.level().source();
    let mass = 1.4 * 0.08 * 0.12 * MaterialSpec::aluminum_6061().density_kg_m3;
    assert!((source.desc.mass_kg / mass - 1.).abs() < 1e-12);
    assert_eq!(
        source.desc.fem_safety_factor,
        project.current().study.payload.safety_factor
    );
    let out = run_cli(&path);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        report.to_string()
    );
}

type Map = BTreeMap<String, Value>;
fn fields(data: &[u8]) -> Map {
    let envelope = Envelope::from_value(&decode_binary(data).unwrap()).unwrap();
    let Value::Map(map) = envelope.data else {
        panic!("no map")
    };
    map
}
fn reseal(mut map: Map) -> Vec<u8> {
    map.remove("digest");
    let hash = asset_db::sha256_hex(&encode_binary(&Value::Map(map.clone())).unwrap());
    map.insert("digest".into(), Value::Str(hash));
    encode_binary(
        &Envelope {
            schema: 1,
            data: Value::Map(map),
        }
        .to_value(),
    )
    .unwrap()
}
fn retag(fem: &[u8], key: &str, value: Json) -> Vec<u8> {
    let mut data = json(fem);
    data.insert(key.into(), value);
    to_json_canonical(&Json::Object(data)).unwrap().into_bytes()
}

#[test]
fn tampered_or_stale_fem_geometry_revision_is_refused() {
    let mut project =
        EngineeringProject::new("rail", spec(1000.), &scene(), [0.5, 1.8, 1.25], 12.96).unwrap();
    project.revise(spec(1400.)).unwrap();
    let rev = project.geometry_revision();
    let part = project.document().verified_part("rail").unwrap().clone();
    let saved = project.encode().unwrap();
    let Value::Bytes(fem) = fields(&saved)["fem"].clone() else {
        panic!("fem blob")
    };

    for forged in [rev - 1, rev + 1, 0] {
        let tampered = retag(&fem, "geometry_revision", Json::Int(forged as i64));
        let why = verify_fem_export(&part, &tampered).unwrap_err();
        assert!(why.contains("stale FEM result"), "{why}");
        // A resealed project, so only the revision binding can catch it.
        let mut m = fields(&saved);
        m.insert("fem".into(), Value::Bytes(tampered));
        let why = EngineeringProject::decode(&reseal(m))
            .err()
            .expect("accepted a tampered FEM geometry_revision");
        assert!(
            why.contains("stale FEM result") && why.contains("geometry_revision"),
            "{why}"
        );
    }
    // Other bindings fail closed as well.
    for (key, value) in [
        ("unit", Json::String("mm".into())),
        ("material", Json::String("Structural steel".into())),
        ("part_id", Json::String("other".into())),
        ("source_sha256", Json::String("0".repeat(64))),
        ("mesh_convergence_verified", Json::Bool(true)),
    ] {
        assert!(
            verify_fem_export(&part, &retag(&fem, key, value)).is_err(),
            "accepted a forged {key}"
        );
    }
    verify_fem_export(&part, &fem).unwrap();
    assert_eq!(
        EngineeringProject::decode(&saved)
            .unwrap()
            .geometry_revision(),
        rev
    );

    // Live document: a FEM result from before a CAD edit is refused afterwards,
    // and a fresh solve binds to the new revision.
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState::default();
    let material = MaterialSpec::structural_steel();
    doc.publish_cad_part("beam2", [2.0, 0.14, 0.1], material.clone(), 8, 12)
        .unwrap();
    let r =
        execute_real_fem_solve_with_spec(&mut sim, &mut doc, "beam2", [2.0, 0.14, 0.1], &material)
            .unwrap();
    let old = doc.db.get_by_uri(&r.asset_uri).unwrap().payload.clone();
    let before = doc.verified_part("beam2").unwrap().geometry_revision;
    doc.publish_cad_part("beam2", [2.5, 0.14, 0.1], material.clone(), 8, 12)
        .unwrap();
    let edited = doc.verified_part("beam2").unwrap().clone();
    assert!(edited.geometry_revision > before);
    assert!(
        verify_fem_export(&edited, &old)
            .unwrap_err()
            .contains("geometry_revision")
    );
    // A solve against the superseded dimensions is refused.
    assert!(
        execute_real_fem_solve_with_spec(&mut sim, &mut doc, "beam2", [2.0, 0.14, 0.1], &material)
            .is_err()
    );
    let r =
        execute_real_fem_solve_with_spec(&mut sim, &mut doc, "beam2", [2.5, 0.14, 0.1], &material)
            .unwrap();
    let fresh = doc.db.get_by_uri(&r.asset_uri).unwrap().payload.clone();
    let part = doc.verified_part("beam2").unwrap();
    verify_fem_export(part, &fresh).unwrap();
    assert_eq!(
        json(&fresh)["geometry_revision"].as_u64(),
        Some(edited.geometry_revision)
    );
    let body = doc.spawn_bound_game_body("beam2").unwrap();
    assert_eq!(body.part.geometry_revision, edited.geometry_revision);
    assert!((body.desc.mass_kg - 2.5 * 0.14 * 0.1 * material.density_kg_m3).abs() < 1e-9);
}

/// The flag must be exactly what the exported refinement numbers imply.
fn assert_flag_matches_refinement(data: &BTreeMap<String, Json>) -> bool {
    let verified = data["mesh_convergence_verified"].as_bool().unwrap();
    assert_eq!(
        data["mesh_convergence_tol_pct"].as_f64(),
        Some(MESH_CONVERGENCE_TOL_PCT)
    );
    let Some(fine) = data["refinement"].as_object() else {
        assert!(!verified, "no refinement but verified");
        assert_eq!(data["mesh_convergence_status"].as_str(), Some("unchecked"));
        return false;
    };
    let within = [
        "peak_change_pct",
        "rms_change_pct",
        "max_y_change_pct",
        "loaded_mean_change_pct",
    ]
    .iter()
    .all(|k| {
        fine[*k]
            .as_f64()
            .is_some_and(|d| d.abs() <= MESH_CONVERGENCE_TOL_PCT)
    });
    let stable = fine["peak_location_stable"].as_bool().unwrap();
    assert_eq!(verified, within && stable);
    assert_eq!(fine["converged"].as_bool(), Some(verified));
    let status = if verified { "converged" } else { "unconverged" };
    assert_eq!(data["mesh_convergence_status"].as_str(), Some(status));
    // Outputs that need a converged mesh are withheld otherwise.
    assert_eq!((data["converged_sf"] == Json::Null), !verified);
    assert_eq!(
        (data["converged_max_von_mises_pa"] == Json::Null),
        !verified
    );
    verified
}

#[test]
fn mesh_convergence_flag_comes_from_a_refinement_comparison() {
    // A distributed strip on a pin and roller: smooth stress, stable peak.
    let mut doc = LiveDocument::new();
    let mut sim = SimStudioState {
        preset_idx: 1,
        supported_strip: true,
        ..Default::default()
    };
    let strip = check_fem_mesh(&mut sim, &mut doc).unwrap();
    let data = json(&doc.db.get_by_uri(&strip.asset_uri).unwrap().payload);
    assert!(strip.mesh_convergence_verified);
    assert!(assert_flag_matches_refinement(&data));
    let fine = strip.refinement.as_ref().unwrap();
    assert!(fine.converged && fine.peak_location_stable);
    assert_eq!(
        data["converged_max_von_mises_pa"].as_f64(),
        Some(fine.peak_pa)
    );
    assert_eq!(
        data["converged_sf"].as_f64(),
        Some(MaterialSpec::structural_steel().yield_strength_pa / fine.peak_pa)
    );

    // The same model without refinement is unchecked, never assumed.
    let plain = execute_real_fem_solve(&mut sim, &mut doc).unwrap();
    assert!(!plain.mesh_convergence_verified);
    assert!(!assert_flag_matches_refinement(&json(
        &doc.db.get_by_uri(&plain.asset_uri).unwrap().payload
    )));

    // A line load concentrates stress: the peak keeps rising under refinement.
    sim.supported_strip = false;
    let line = check_fem_mesh(&mut sim, &mut doc).unwrap();
    assert!(!line.mesh_convergence_verified);
    assert!(line.refinement.as_ref().unwrap().peak_change_pct.unwrap() > MESH_CONVERGENCE_TOL_PCT);
    assert!(!assert_flag_matches_refinement(&json(
        &doc.db.get_by_uri(&line.asset_uri).unwrap().payload
    )));

    // A clamped root is singular: the peak migrates toward the corner.
    let mut short = SimStudioState {
        length_m: 1.0,
        ..Default::default()
    };
    let clamp = check_fem_mesh(&mut short, &mut LiveDocument::new()).unwrap();
    let fine = clamp.refinement.as_ref().unwrap();
    assert!(!fine.peak_location_stable);
    assert!(!clamp.mesh_convergence_verified);

    // Zero load leaves every relative change undefined.
    let mut zero = SimStudioState {
        load_kn: 0.,
        ..Default::default()
    };
    assert!(
        !check_fem_mesh(&mut zero, &mut LiveDocument::new())
            .unwrap()
            .mesh_convergence_verified
    );

    // CAD studies use the same check and bind it to the CAD revision.
    let mut doc = LiveDocument::new();
    let part = doc
        .publish_cad_part(
            "plate",
            [2.0, 0.14, 0.1],
            MaterialSpec::structural_steel(),
            8,
            12,
        )
        .unwrap();
    let mut sim = SimStudioState {
        preset_idx: 1,
        supported_strip: true,
        ..Default::default()
    };
    let cad = check_cad_fem_mesh(&mut sim, &mut doc, &part).unwrap();
    let payload = doc.db.get_by_uri(&cad.asset_uri).unwrap().payload.clone();
    let data = json(&payload);
    assert!(assert_flag_matches_refinement(&data));
    assert_eq!(
        data["geometry_revision"].as_u64(),
        Some(part.geometry_revision)
    );
    let current = doc.verified_part("plate").unwrap();
    verify_fem_export(current, &payload).unwrap();
    // A convergence claim stripped of its passing check is refused.
    let forged = retag(&payload, "refinement", Json::Null);
    assert!(verify_fem_export(current, &forged).is_err());
}

/// Rewrites one field of the exported refinement object.
fn reforge(fem: &[u8], edit: impl FnOnce(&mut BTreeMap<String, Json>)) -> Vec<u8> {
    let mut fine = json(fem)["refinement"].as_object().unwrap().clone();
    edit(&mut fine);
    retag(fem, "refinement", Json::Object(fine))
}

#[test]
fn forged_refinement_evidence_is_refused() {
    let mut doc = LiveDocument::new();
    let material = MaterialSpec::structural_steel();
    let part = doc
        .publish_cad_part("plate", [2.0, 0.14, 0.1], material, 8, 12)
        .unwrap();
    let mut sim = SimStudioState {
        preset_idx: 1,
        supported_strip: true,
        ..Default::default()
    };
    let cad = check_cad_fem_mesh(&mut sim, &mut doc, &part).unwrap();
    let good = doc.db.get_by_uri(&cad.asset_uri).unwrap().payload.clone();
    let part = doc.verified_part("plate").unwrap().clone();
    verify_fem_export(&part, &good).unwrap();
    let refuse = |fem: &[u8], what: &str| {
        let why = verify_fem_export(&part, fem)
            .err()
            .unwrap_or_else(|| panic!("accepted {what}"));
        assert!(why.contains("FEM"), "{what}: {why}");
    };

    // Missing or undefined metrics.
    for key in [
        "peak_change_pct",
        "rms_change_pct",
        "max_y_change_pct",
        "loaded_mean_change_pct",
        "peak_location_stable",
        "mesh_cells",
        "max_von_mises_pa",
        "converged",
    ] {
        refuse(&reforge(&good, |f| drop(f.remove(key))), key);
    }
    refuse(
        &reforge(&good, |f| {
            f.insert("peak_change_pct".into(), Json::Null);
        }),
        "a null peak_change_pct",
    );
    // A peak change over tolerance, alone or with a matching refined peak.
    refuse(
        &reforge(&good, |f| {
            f.insert("peak_change_pct".into(), Json::Float(50.0));
        }),
        "peak_change_pct 50",
    );
    let coarse = json(&good)["max_von_mises_pa"].as_f64().unwrap();
    refuse(
        &reforge(&good, |f| {
            f.insert("max_von_mises_pa".into(), Json::Float(1.5 * coarse));
            f.insert("peak_change_pct".into(), Json::Float(50.0));
        }),
        "a consistent 50% peak change",
    );
    // A moving peak never converges.
    refuse(
        &reforge(&good, |f| {
            f.insert("peak_location_stable".into(), Json::Bool(false));
        }),
        "an unstable peak",
    );
    // A refined mesh that is not finer.
    refuse(
        &reforge(&good, |f| {
            f.insert(
                "mesh_cells".into(),
                Json::Array(vec![Json::Int(16), Json::Int(2), Json::Int(2)]),
            );
        }),
        "a refined mesh equal to the solved mesh",
    );
    // A loosened or bogus tolerance.
    for tol in [50.0, 0.0, -1.0] {
        refuse(
            &retag(&good, "mesh_convergence_tol_pct", Json::Float(tol)),
            "a bogus tolerance",
        );
    }
    // Released values must be the refined mesh's.
    for (key, value) in [
        ("converged_max_von_mises_pa", Json::Float(coarse * 0.5)),
        ("converged_max_von_mises_pa", Json::Null),
        ("converged_sf", Json::Float(100.0)),
        ("converged_sf", Json::Null),
    ] {
        refuse(&retag(&good, key, value), key);
    }

    // A failed refinement may not be relabelled as unchecked or converged.
    sim.supported_strip = false;
    let line = check_cad_fem_mesh(&mut sim, &mut doc, &part).unwrap();
    let failed = doc.db.get_by_uri(&line.asset_uri).unwrap().payload.clone();
    let part = doc.verified_part("plate").unwrap().clone();
    assert!(!line.mesh_convergence_verified);
    verify_fem_export(&part, &failed).unwrap();
    for status in ["unchecked", "converged"] {
        let bogus = retag(
            &failed,
            "mesh_convergence_status",
            Json::String(status.into()),
        );
        assert!(
            verify_fem_export(&part, &bogus).is_err(),
            "accepted status {status} for a failed refinement"
        );
    }
    // Nor flipped to converged with every self-declared flag agreeing.
    let mut flipped = json(&reforge(&failed, |f| {
        f.insert("converged".into(), Json::Bool(true));
    }));
    let peak = flipped["refinement"].as_object().unwrap()["max_von_mises_pa"]
        .as_f64()
        .unwrap();
    flipped.insert("mesh_convergence_verified".into(), Json::Bool(true));
    flipped.insert(
        "mesh_convergence_status".into(),
        Json::String("converged".into()),
    );
    flipped.insert("converged_max_von_mises_pa".into(), Json::Float(peak));
    flipped.insert(
        "converged_sf".into(),
        Json::Float(part.phys.material.yield_strength_pa / peak),
    );
    let flipped = to_json_canonical(&Json::Object(flipped)).unwrap();
    assert!(verify_fem_export(&part, flipped.as_bytes()).is_err());
}

#[test]
fn overflowing_or_unbacked_peak_evidence_is_refused() {
    let mut doc = LiveDocument::new();
    let material = MaterialSpec::structural_steel();
    let part = doc
        .publish_cad_part("plate", [2.0, 0.14, 0.1], material, 8, 12)
        .unwrap();
    let mut sim = SimStudioState {
        preset_idx: 1,
        supported_strip: true,
        ..Default::default()
    };
    let cad = check_cad_fem_mesh(&mut sim, &mut doc, &part).unwrap();
    let good = doc.db.get_by_uri(&cad.asset_uri).unwrap().payload.clone();
    let part = doc.verified_part("plate").unwrap().clone();
    verify_fem_export(&part, &good).unwrap();
    let yield_pa = part.phys.material.yield_strength_pa;
    let refuse = |fem: &[u8], what: &str, reason: &str| {
        let why = verify_fem_export(&part, fem)
            .err()
            .unwrap_or_else(|| panic!("accepted {what}"));
        assert!(why.contains(reason), "{what}: {why}");
    };
    // Rewrites the coarse and refined peak and the released values to match.
    let with_peaks = |coarse: f64, fine: f64, sf: f64| {
        let mut data = json(&reforge(&good, |f| {
            f.insert("max_von_mises_pa".into(), Json::Float(fine));
            f.insert("peak_change_pct".into(), Json::Float(0.0));
        }));
        data.insert("max_von_mises_pa".into(), Json::Float(coarse));
        data.insert("converged_max_von_mises_pa".into(), Json::Float(fine));
        data.insert("converged_sf".into(), Json::Float(sf));
        to_json_canonical(&Json::Object(data)).unwrap().into_bytes()
    };

    // A peak ratio that overflows to infinity cannot satisfy `<= inf`.
    refuse(
        &with_peaks(1e-300, 1e300, yield_pa / 1e300),
        "an overflowing peak change",
        "peak_change_pct does not match",
    );
    // A subnormal refined peak makes the safety factor infinite, which no
    // released safety factor may match.
    let tiny = 1e-320;
    assert!((yield_pa / tiny).is_infinite());
    for sf in [1.0, f64::MAX] {
        refuse(
            &with_peaks(tiny, tiny, sf),
            "an infinite safety factor",
            "converged stress or safety factor",
        );
    }

    // A peak that moves, vanishes or is malformed is not stable.
    let fine_peak = json(&good)["refinement"].as_object().unwrap()["peak_position_m"]
        .as_array()
        .unwrap()
        .to_vec();
    let mut moved = fine_peak.clone();
    moved[0] = Json::Float(moved[0].as_f64().unwrap() - 1.0);
    let moving = reforge(&good, |f| {
        f.insert("peak_position_m".into(), Json::Array(moved));
    });
    refuse(&moving, "a moving peak", "peak_location_stable contradicts");
    refuse(
        &reforge(&good, |f| {
            f.insert("peak_position_m".into(), Json::Null);
        }),
        "a null refined peak",
        "peak_location_stable contradicts",
    );
    refuse(
        &retag(&good, "peak_position_m", Json::Null),
        "a null coarse peak",
        "peak_location_stable contradicts",
    );
    for bad in [
        Json::Array(fine_peak[..2].to_vec()),
        Json::String("tip".into()),
        Json::Array(vec![Json::Float(0.0), Json::Null, Json::Float(0.0)]),
    ] {
        refuse(
            &reforge(&good, |f| {
                f.insert("peak_position_m".into(), bad);
            }),
            "a malformed refined peak",
            "peak_position_m is not three finite numbers",
        );
    }
    // JSON cannot carry a non-finite float, but an overflowing literal can.
    let overflow = reforge(&good, |f| {
        let mut far = fine_peak.clone();
        far[0] = Json::String("OVERFLOW".into());
        f.insert("peak_position_m".into(), Json::Array(far));
    });
    let overflow = String::from_utf8(overflow)
        .unwrap()
        .replace("\"OVERFLOW\"", "1e999");
    refuse(overflow.as_bytes(), "an overflowing refined peak", "FEM");
    refuse(
        &reforge(&good, |f| drop(f.remove("peak_position_m"))),
        "a missing refined peak",
        "lacks peak_position_m",
    );
}
