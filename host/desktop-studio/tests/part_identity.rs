use asset_db::AssetKind;
use desktop_studio::capability_pipeline::{
    CadFemExportSpec, CapabilityPipeline, execute_real_cad_solid, execute_real_fem_solve_with_spec,
};
use desktop_studio::studio_shell::{CadStudioState, SimStudioState};
use live_link::{LiveDocument, MaterialSpec, SpatialFrame};
use std::fs;
use std::path::PathBuf;

const ID: &str = "plate";
const STEP: &str = "cad://exports/plate.step";

fn output(name: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    foundation::native::resolve_scratch_dir(None)
        .join(format!("part-{name}-{}-{nonce}", std::process::id()))
}

fn spec() -> CadFemExportSpec {
    CadFemExportSpec {
        part_id: ID.into(),
        dims_mm: [350., 42., 70.],
        tip_load_kn: 0.275,
        material: MaterialSpec {
            name: "test 6061".into(),
            density_kg_m3: 2733.,
            friction_coeff: 0.32,
            restitution_coeff: 0.41,
            ..MaterialSpec::aluminum_6061()
        },
    }
}

#[test]
fn stale_source_or_analysis_is_not_a_spawnable_body() {
    for uri in ["live://cad/plate", "live://fem/plate"] {
        let mut doc = LiveDocument::new();
        CapabilityPipeline::new()
            .run_cad_fem_export(&mut doc, &spec(), &output("revoked"))
            .unwrap();
        let pin = doc.db.get_by_uri(uri).unwrap().clone();
        doc.db
            .upsert(uri, pin.kind, vec![0x42], pin.metadata.clone());
        doc.db
            .upsert(uri, pin.kind, (*pin.payload).clone(), pin.metadata);
        assert_eq!(doc.db.get(pin.id).unwrap().version, pin.version + 2);
        assert!(
            doc.spawn_game_body(ID).is_err(),
            "same bytes, newer revision {uri}"
        );
    }
}

#[test]
fn a_fillet_is_neither_a_box_study_nor_a_box_body() {
    let mut doc = LiveDocument::new();
    let material = spec().material;
    let cad =
        execute_real_cad_solid(&mut CadStudioState::default(), &mut doc, material.clone()).unwrap();
    assert!(cad.face_count > 6, "must actually exercise a fillet");
    let before = doc.get_part(&cad.part_id).unwrap().clone();
    assert!(
        execute_real_fem_solve_with_spec(
            &mut SimStudioState::default(),
            &mut doc,
            &cad.part_id,
            before.dimensions_m,
            &material
        )
        .is_err()
    );
    assert_eq!(doc.get_part(&cad.part_id), Some(&before));
    assert!(doc.spawn_game_body(&cad.part_id).is_err());
}

#[test]
fn both_products_name_the_same_cad_source() {
    let mut doc = LiveDocument::new();
    let out = output("binding");
    let job = spec();
    let report = CapabilityPipeline::new()
        .run_cad_fem_export(&mut doc, &job, &out)
        .unwrap();
    let part = doc.get_part(ID).unwrap();
    let cad = doc.db.source_revision(part.asset_id).unwrap();
    assert_eq!(part.source_frame, SpatialFrame::cad_brep());
    let body = &report.body;
    doc.validate_game_body(body).unwrap();
    assert_eq!(&body.part, part);
    assert_eq!(body.frame, SpatialFrame::rigid_body());
    assert_eq!(body.part.phys.material, job.material);
    let dims = [0.35_f64, 0.07, 0.042];
    let mass = dims.into_iter().product::<f64>() * 2733.;
    let [x, y, z] = dims;
    let inertia = [y * y + z * z, x * x + z * z, x * x + y * y].map(|v| v * mass / 12.);
    for i in 0..3 {
        assert!((body.desc.half_extents_m[i] - dims[i] / 2.).abs() < 1e-15);
        assert!((body.desc.inertia_diag[i] - inertia[i]).abs() < 1e-14);
    }
    assert!((body.desc.mass_kg - mass).abs() < 1e-12);
    assert!((report.mass_kg - mass).abs() < 1e-12);
    assert_eq!(body.desc.friction_coeff, 0.32);
    assert_eq!(body.desc.restitution_coeff, 0.41);
    let step = fs::read(out.join("plate.step")).unwrap();
    let step_hash = asset_db::sha256_hex(&step);
    assert_eq!(*doc.db.get_by_uri(STEP).unwrap().payload, step);
    let solution = fs::read(out.join("fem_solution.json")).unwrap();
    assert_eq!(
        *doc.db.get_by_uri(&report.fem_uri).unwrap().payload,
        solution
    );
    let json = foundation::json::parse_json(std::str::from_utf8(&solution).unwrap()).unwrap();
    let data = json.as_object().unwrap();
    assert_eq!(data["material"].as_str(), Some("test 6061"));
    assert_eq!(data["sf"].as_f64(), body.desc.fem_safety_factor);
    assert_eq!(
        data["source_manifest_sha256"].as_str(),
        Some(cad.manifest_sha256.as_str())
    );
    assert_eq!(data["step_sha256"].as_str(), Some(step_hash.as_str()));
    assert_eq!(data["source_unit"].as_str(), Some("mm"));
    assert_eq!(data["source_up_axis"].as_str(), Some("Z"));
    assert_eq!(data["unit"].as_str(), Some("m"));
    assert_eq!(data["up_axis"].as_str(), Some("Y"));
    assert_eq!(data["origin"].as_str(), Some("CornerMin"));
    println!(
        "expected_mass={mass} body_mass={} report_mass={} inertia={:?} step={} source={}",
        body.desc.mass_kg, report.mass_kg, body.desc.inertia_diag, step_hash, cad.manifest_sha256
    );
    for uri in [STEP, report.fem_uri.as_str(), "live://fem/plate"] {
        let item = doc.db.get_by_uri(uri).unwrap();
        assert_eq!(
            item.metadata.get("geometry_revision"),
            Some(&part.geometry_revision.to_string())
        );
        assert_eq!(item.metadata["source_manifest_sha256"], cad.manifest_sha256);
        assert_eq!(item.metadata["source_version"], cad.version.to_string());
        assert_eq!(item.metadata["source_asset"], cad.id.0.to_string());
        assert_eq!(item.metadata["source_sha256"], cad.payload_sha256);
        assert_eq!(item.metadata["step_sha256"], step_hash);
        assert_eq!(doc.db.dependencies(item.id), [cad.id]);
    }
}

#[cfg(windows)]
#[test]
fn denied_second_replace_preserves_pending_events_and_entire_pair() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut doc = LiveDocument::new();
    let out = output("locked");
    let mut job = spec();
    let pipeline = CapabilityPipeline::new();
    pipeline.run_cad_fem_export(&mut doc, &job, &out).unwrap();
    let queue = doc.subscribe("audit", None);
    doc.db
        .upsert("other", AssetKind::Generic, vec![4], Default::default());
    let part = doc.get_part(ID).unwrap().clone();
    let body = doc.spawn_game_body(ID).unwrap();
    let saved = doc.db.records().cloned().collect::<Vec<_>>();
    let paths = [out.join("plate.step"), out.join("fem_solution.json")];
    let old = paths.each_ref().map(|p| fs::read(p).unwrap());
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&paths[1])
        .unwrap();
    job.dims_mm[0] = 600.;
    job.material = MaterialSpec::structural_steel();
    let failure = pipeline
        .run_cad_fem_export(&mut doc, &job, &out)
        .unwrap_err();
    let same = [
        doc.get_part(ID) == Some(&part),
        doc.spawn_game_body(ID).unwrap() == body,
        doc.db.records().eq(&saved),
        fs::read(&paths[0]).unwrap() == old[0],
        fs::read(&paths[1]).unwrap() == old[1],
        doc.db.drain_events(queue).len() == 1,
    ];
    println!("error {failure}, retained part/body/db/step/json/queue {same:?}");
    assert_eq!(same, [true; 6]);
    drop(held);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    pipeline.run_cad_fem_export(&mut doc, &job, &out).unwrap();
    assert!(doc.get_part(ID).unwrap().revision > part.revision);
    assert_ne!(fs::read(&paths[0]).unwrap(), old[0]);
    assert_ne!(fs::read(&paths[1]).unwrap(), old[1]);
}

#[test]
fn conflicting_output_and_unsuitable_destination_do_not_commit_a_part() {
    let mut doc = LiveDocument::new();
    let job = spec();
    let pipeline = CapabilityPipeline::new();
    let out = output("conflict");
    doc.begin_transaction();
    assert!(pipeline.run_cad_fem_export(&mut doc, &job, &out).is_err());
    doc.rollback_transaction().unwrap();
    assert!(!out.exists());
    for uri in [
        STEP,
        "live://cad/plate",
        "live://fem/plate",
        "sim://fem/plate_solution.json",
    ] {
        let id = doc
            .db
            .upsert(uri, AssetKind::Texture, vec![42], Default::default());
        let before = doc.db.get(id).unwrap().clone();
        assert!(pipeline.run_cad_fem_export(&mut doc, &job, &out).is_err());
        assert_eq!(doc.db.get(id), Some(&before));
        assert_eq!(doc.db.asset_count(), 1);
        assert_eq!(doc.part_count(), 0);
        assert!(!out.exists());
        doc.db.remove_by_uri(uri).unwrap();
    }
    fs::create_dir_all(out.join("fem_solution.json")).unwrap();
    fs::write(out.join("plate.step"), b"last good").unwrap();
    assert!(pipeline.run_cad_fem_export(&mut doc, &job, &out).is_err());
    assert_eq!(fs::read(out.join("plate.step")).unwrap(), b"last good");
    assert!(out.join("fem_solution.json").is_dir());
    assert_eq!(doc.db.asset_count(), 0);
    assert_eq!(doc.part_count(), 0);
}
