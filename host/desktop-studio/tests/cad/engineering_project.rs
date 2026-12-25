use desktop_studio::engineering_project::{EngineeringProject, StudySpec, Support};
use foundation::serial::{Envelope, Value, decode_binary, encode_binary};
use game_runtime::{play::FIXED_DT, win32_game::InputState};
use live_link::{
    MaterialSpec, PlayableLevel,
    level::{LevelEntity, LevelEntityKind},
};
use std::{collections::BTreeMap, fs};

fn start(load_kn: f32) -> EngineeringProject {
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
    let spec = StudySpec {
        dims_mm: [1000., 80., 120.],
        material: MaterialSpec::aluminum_6061(),
        load_kn,
        support: Support::Cantilever,
    };
    EngineeringProject::new("rail", spec, &field, [0.5, 1.8, 1.25], 12.96).unwrap()
}
fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} != {b}");
}
fn trajectory(p: &mut EngineeringProject, mass: f64) {
    let dt = f64::from(FIXED_DT);
    for i in 1..=8 {
        p.step(&InputState::default()).unwrap();
        let n = f64::from(i);
        let body = p.level().entity();
        close(body.mass_kg, mass);
        close(body.vel[1], 12.96 / mass - 9.81 * dt * n);
        close(
            body.pos[1],
            1.8 + dt * n * 12.96 / mass - 9.81 * dt * dt * n * (n + 1.) / 2.,
        );
    }
}
#[test]
fn regenerated_prism_drives_solver_and_running_body() {
    let mut project = start(0.75);
    trajectory(&mut project, 25.92);
    let old = project.encode().unwrap();
    let body = project.level().source().clone();
    let id = project.level().entity().id;
    let next = StudySpec {
        dims_mm: [1400., 110., 170.],
        material: MaterialSpec::structural_steel(),
        load_kn: 1.25,
        support: Support::PinRoller,
    };
    project.revise(next.clone()).unwrap();
    assert_eq!(project.level().game().world.tick, 8);
    assert_eq!(project.level().entity().id, id);
    assert!(project.document().validate_game_body(&body).is_err());
    assert_eq!(project.generation(), 2);
    let model = project.part();
    assert_eq!(model.revision(), 3);
    close(
        model
            .final_solid()
            .unwrap()
            .mass_properties()
            .unwrap()
            .volume_mm3
            / 1e9,
        1.4 * 0.11 * 0.17,
    );
    let source = &project.level().source().part;
    let hash = asset_db::sha256_hex(project.step_bytes());
    assert!(
        std::str::from_utf8(project.step_bytes())
            .unwrap()
            .contains("FILE_NAME('rail-r2-")
    );
    assert_eq!(source.source.metadata["step_sha256"], hash);
    assert_eq!(source.phys.material, next.material);
    assert!(source.source.version > body.part.source.version);
    assert_eq!(
        project.level().entity().asset_version,
        source.source.version
    );
    for (actual, want) in source.dimensions_m.into_iter().zip([1.4, 0.17, 0.11]) {
        close(actual, want);
    }
    let fem = std::str::from_utf8(project.fem_bytes()).unwrap();
    for s in [
        &source.source.manifest_sha256,
        &hash,
        "pin_roller",
        "top_midspan_line",
        "yield_over_preview_peak",
    ] {
        assert!(fem.contains(s), "missing {s}");
    }
    let updated = project.encode().unwrap();
    assert_ne!(updated, old);
    trajectory(&mut project, 1.4 * 0.11 * 0.17 * 7850.);
    assert_eq!(project.encode().unwrap(), updated);
    let mut reopened = EngineeringProject::decode(&updated).unwrap();
    assert_eq!(reopened.encode().unwrap(), updated);
    assert_eq!(reopened.spec(), &next);
    assert_eq!(reopened.level().game().world.tick, 0);
    trajectory(&mut reopened, 1.4 * 0.11 * 0.17 * 7850.);
    assert_eq!(reopened.level().entity().pos, project.level().entity().pos);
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
    map.remove("digest").unwrap();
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
fn rejection(data: &[u8], why: &str) {
    let error = EngineeringProject::decode(data)
        .err()
        .expect("accepted a mismatched project");
    println!("rejected: {error}");
    assert!(error.contains(why), "{error} should name {why}");
}

#[test]
fn same_ids_and_versions_cannot_attach_a_foreign_study() {
    let project = start(0.75);
    let foreign = start(1.25);
    let id = |p: &EngineeringProject| {
        let a = p.level().source().part.fem_asset.as_ref().unwrap();
        (a.id, a.version)
    };
    assert_eq!(id(&project), id(&foreign));
    let data = project.encode().unwrap();
    let replacement = fields(&foreign.encode().unwrap());
    for (key, reason) in [("fem", "FEM"), ("step", "STEP"), ("level", "stale CAD")] {
        let mut m = fields(&data);
        m.insert(key.into(), replacement[key].clone());
        rejection(&reseal(m), reason);
    }
    let mut m = fields(&data);
    m.insert("units".into(), Value::Str("inches".into()));
    rejection(&reseal(m), "units");
    let mut m = fields(&data);
    m.insert("pcad".into(), Value::Str("substituted cylinder".into()));
    rejection(&reseal(m), "parametric");
    let mut m = fields(&data);
    let Value::List(revs) = m.get_mut("revisions").unwrap() else {
        panic!()
    };
    let Value::Map(entry) = &mut revs[0] else {
        panic!()
    };
    entry.insert("support".into(), Value::Str("unknown".into()));
    rejection(&reseal(m), "support");
    let bad = encode_binary(
        &Envelope {
            schema: 2,
            data: Value::Map(fields(&data)),
        }
        .to_value(),
    )
    .unwrap();
    rejection(&bad, "schema");
    let mut m = fields(&data);
    m.insert("digest".into(), Value::Str("altered".into()));
    let damaged = encode_binary(
        &Envelope {
            schema: 1,
            data: Value::Map(m),
        }
        .to_value(),
    )
    .unwrap();
    rejection(&damaged, "checksum");
    assert!(EngineeringProject::decode(&data[..data.len() - 2]).is_err());
}

#[test]
fn bad_edits_and_failed_save_preserve_the_old_revision() {
    let mut p = start(0.75);
    let base = foundation::native::resolve_scratch_dir(None)
        .join(format!("engineering-{}", std::process::id()));
    fs::create_dir(&base).unwrap();
    let first = base.join("first.bs");
    let before = p.encode().unwrap();
    p.save_new(&first).unwrap();
    let mut edit = p.spec().clone();
    edit.material.poisson_ratio = 0.6;
    assert!(p.revise(edit).is_err());
    let mut edit = p.spec().clone();
    edit.dims_mm[0] = 20_000.;
    assert!(p.revise(edit).is_err());
    assert!(p.revise(p.spec().clone()).is_err());
    assert_eq!(p.encode().unwrap(), before);
    let mut edit = p.spec().clone();
    edit.load_kn = 1.5;
    let deflection = p
        .level()
        .source()
        .part
        .fem
        .as_ref()
        .unwrap()
        .max_displacement_m;
    p.revise(edit).unwrap();
    close(
        p.level()
            .source()
            .part
            .fem
            .as_ref()
            .unwrap()
            .max_displacement_m,
        2. * deflection,
    );
    assert!(p.save_new(&first).is_err());
    assert!(p.save_new(&base.join("missing/next.bs")).is_err());
    assert_eq!(fs::read(&first).unwrap(), before);
    assert_eq!(
        EngineeringProject::open(&first).unwrap().encode().unwrap(),
        before
    );
    let second = base.join("next.bs");
    p.save_new(&second).unwrap();
    assert_ne!(fs::read(second).unwrap(), before);
}
