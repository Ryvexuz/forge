use desktop_studio::capability_pipeline::{CadFemExportSpec, CapabilityPipeline};
use desktop_studio::game_preview::StudyLevel;
use game_runtime::{
    play::{FIXED_DT, PlayableGame},
    win32_game::InputState,
};
use live_link::{
    BoundGameBody, LiveDocument, MaterialSpec,
    level::{LevelEntity, LevelEntityKind, PlayableLevel},
};
use rigid_body::body::Shape;

fn scene() -> PlayableLevel {
    let mut l = PlayableLevel::new("Workshop");
    l.player_spawn = [0., 0., 4.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, l.player_spawn),
        (2, LevelEntityKind::Crystal, [0., 0., -7.]),
    ] {
        l.entities.push(LevelEntity {
            id,
            name: format!("Item{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    l
}
fn study(
    doc: &mut LiveDocument,
    id: &str,
    dims_mm: [f64; 3],
    density: f64,
    bounce: f64,
) -> BoundGameBody {
    let job = CadFemExportSpec {
        part_id: id.into(),
        dims_mm,
        tip_load_kn: 0.125,
        material: MaterialSpec {
            name: "Test alloy".into(),
            density_kg_m3: density,
            restitution_coeff: bounce,
            friction_coeff: 0.27,
            ..MaterialSpec::aluminum_6061()
        },
    };
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("study-{id}-{}", std::process::id()));
    CapabilityPipeline::new()
        .run_cad_fem_export(doc, &job, &dir)
        .unwrap()
        .body
}
fn close(a: f64, b: f64, eps: f64) {
    assert!((a - b).abs() <= eps, "actual={a} expected={b} limit={eps}");
}

#[test]
fn revised_level_uses_the_collider_mass_and_impulse_once_per_tick() {
    let mut doc = LiveDocument::new();
    let old = study(&mut doc, "rail", [500., 60., 80.], 2500., 0.18);
    let scene = scene();
    let pos = [0.8, 1.6, 1.];
    let mut level = StudyLevel::spawn(&doc, &scene, &old, pos, 3.).unwrap();
    let before = level.save(&doc).unwrap();
    let id = level.entity().id;
    close(level.body().kind.mass(), 6., 1e-12);
    close(level.entity().vel[1], 0.5, 1e-12);
    let input = InputState {
        forward: true,
        ..Default::default()
    };
    for _ in 0..8 {
        level.step(&doc, &input).unwrap();
    }
    let player = level.game().player_pos;
    assert!(player[2] < scene.player_spawn[2]);
    let prev = level.entity().clone();
    let next = study(&mut doc, "rail", [750., 80., 120.], 2750., 0.72);
    assert!(level.step(&doc, &input).is_err());
    assert!(level.save(&doc).is_err());
    assert!(StudyLevel::open(&doc, &before).is_err());
    let mut stale = next.clone();
    stale.part.fem_asset = old.part.fem_asset.clone();
    assert!(level.replace(&doc, &stale).is_err());
    assert_eq!(level.entity(), &prev);
    assert_eq!(level.game().world.tick, 8);
    level.replace(&doc, &next).unwrap();
    assert_eq!(level.game().player_pos, player);
    assert_eq!(level.entity().id, id);
    assert_eq!(level.game().world.tick, 8);
    assert_eq!(
        level.entity().asset_hash,
        doc.db.get(next.part.asset_id).unwrap().content_hash
    );
    assert_ne!(level.entity().asset_hash, prev.asset_hash);
    assert_eq!(level.entity().asset_version, next.part.source.version);
    let saved = level.save(&doc).unwrap();
    let mut reopened = StudyLevel::open(&doc, &saved).unwrap();
    assert_eq!(reopened.save(&doc).unwrap(), saved);
    assert_eq!(reopened.game().world.tick, 0);
    assert_eq!(reopened.source().part.fem, next.part.fem);
    let mass = 0.75 * 0.12 * 0.08 * 2750.;
    for run in [&mut level, &mut reopened] {
        close(run.body().kind.mass(), mass, 1e-12);
        close(run.entity().mass_kg, mass, 1e-12);
        close(run.body().friction, 0.27, 1e-14);
        close(run.entity().restitution, 0.72, 1e-14);
        let Shape::Box { half_extents } = run.body().shape else {
            panic!("expected a box")
        };
        for (a, b) in half_extents.to_array().into_iter().zip([0.375, 0.06, 0.04]) {
            close(a, b, 1e-13);
        }
        let dt = f64::from(FIXED_DT);
        for n in 1..=12 {
            run.step(&doc, &input).unwrap();
            let k = f64::from(n);
            close(run.entity().vel[1], 3. / mass - 9.81 * dt * k, 1e-10);
            close(
                run.entity().pos[1],
                1.6 + dt * k * 3. / mass - 9.81 * dt * dt * k * (k + 1.) / 2.,
                1e-10,
            );
        }
    }
    assert_eq!(level.entity(), reopened.entity());
}

#[test]
fn reloaded_box_rebounds_from_its_lower_face_and_reaches_the_frame() {
    let mut doc = LiveDocument::new();
    let l = scene();
    let mut plain = PlayableGame::from_habit(&l).unwrap();
    let mut background = vec![0; 640 * 360 * 4];
    plain.render_frame(&mut background, 640, 360);
    let mut hits = Vec::new();
    for bounce in [0.15, 0.8] {
        let b = study(&mut doc, "beam", [800., 130., 180.], 2600., bounce);
        let level = StudyLevel::spawn(&doc, &l, &b, [0.8, 1.7, 1.], 0.).unwrap();
        let mut reopened = StudyLevel::open(&doc, &level.save(&doc).unwrap()).unwrap();
        let mut frame = vec![0; background.len()];
        reopened.render(&doc, &mut frame, 640, 360).unwrap();
        let changed = frame
            .as_chunks::<4>()
            .0
            .iter()
            .zip(background.as_chunks::<4>().0)
            .filter(|(x, y)| x != y)
            .count();
        assert!(changed > 40, "only {changed} pixels");
        for n in 1..=60 {
            let previous = reopened.body().linear_velocity.y;
            reopened.step(&doc, &InputState::default()).unwrap();
            let v = reopened.entity().vel[1];
            assert!(
                reopened.entity().pos[1] >= 0.09 - 1e-10,
                "buried at tick {n}"
            );
            if v > 0. && previous < 0. {
                let ratio = v / (-previous + 9.81 * f64::from(FIXED_DT));
                println!(
                    "bounce={bounce} frame={n} y={} restitution={ratio} pixels={changed}",
                    reopened.entity().pos[1]
                );
                close(ratio, bounce, 1e-6);
                // Tick 34 crosses the lower face. A point would not hit
                // the plane until the next tick.
                assert_eq!(n, 34);
                assert!(reopened.entity().pos[1] >= 0.09);
                hits.push(v);
                break;
            }
        }
    }
    assert_eq!(hits.len(), 2);
    assert!(hits[1] > 4. * hits[0]);
}

#[test]
fn invalid_edits_and_altered_files_fail_before_play() {
    let mut doc = LiveDocument::new();
    let l = scene();
    let body = study(&mut doc, "bar", [420., 60., 80.], 2600., 0.4);
    for pos in [[0., 0.01, 0.], [48., 2., 0.], [f64::NAN, 2., 0.]] {
        assert!(StudyLevel::spawn(&doc, &l, &body, pos, 0.).is_err());
    }
    let mut level = StudyLevel::spawn(&doc, &l, &body, [0., 1., 0.], 0.).unwrap();
    let mut bytes = level.save(&doc).unwrap();
    let bad_input = InputState {
        mouse_dx: f32::MAX,
        ..Default::default()
    };
    assert!(level.step(&doc, &bad_input).is_err());
    assert_eq!(level.entity().pos, [0., 1., 0.]);
    assert!(StudyLevel::open(&doc, &bytes[..bytes.len() - 1]).is_err());
    bytes[10] ^= 1;
    assert!(StudyLevel::open(&doc, &bytes).is_err());
    doc.begin_transaction();
    assert!(level.step(&doc, &InputState::default()).is_err());
    doc.rollback_transaction().unwrap();
    let mut frame = [9; 16];
    assert!(level.render(&doc, &mut frame, usize::MAX, 2).is_err());
    assert_eq!(frame, [9; 16]);
    assert_eq!(level.game().world.tick, 0);
}

#[test]
fn a_live_body_never_advertises_an_edit_with_the_old_physics() {
    let mut doc = LiveDocument::new();
    let mut rt = game_runtime::GameRuntime::default();
    let first = study(&mut doc, "channel", [500., 60., 80.], 2500., 0.18);
    rt.bind_live_document(&mut doc, "revised-part");
    let id = rt
        .spawn_from_live_link(&doc, "channel", "left support", [2., 0.4, 1.])
        .unwrap();
    let next = study(&mut doc, "channel", [750., 80., 120.], 2750., 0.72);
    assert_ne!(first.part.source.version, next.part.source.version);
    assert!(rt.sync_live_assets(&mut doc) > 0);
    let ent = &rt.entities[&id];
    assert_eq!(ent.asset_version, next.part.source.version);
    close(ent.mass_kg, 0.75 * 0.12 * 0.08 * 2750., 1e-12);
    close(ent.restitution, 0.72, 1e-14);
    let good = ent.clone();
    let input = doc.db.get(next.part.asset_id).unwrap().clone();
    doc.db.upsert(
        input.uri,
        input.kind,
        b"unverified".to_vec(),
        input.metadata,
    );
    assert_eq!(rt.sync_live_assets(&mut doc), 0);
    assert_eq!(rt.entities[&id], good);
}

#[test]
fn subgram_live_mass_survives_spawn_and_transaction_rollback() {
    let mut doc = LiveDocument::new();
    let material = MaterialSpec::aluminum_6061();
    doc.publish_cad_part("pin", [0.005; 3], material.clone(), 8, 12)
        .unwrap();
    let mut rt = game_runtime::GameRuntime::default();
    rt.bind_live_document(&mut doc, "pin");
    let id = rt
        .spawn_from_live_link(&doc, "pin", "pin", [0.; 3])
        .unwrap();
    close(rt.entities[&id].mass_kg, 0.0003375, 1e-15);
    doc.begin_transaction();
    doc.publish_cad_part("pin", [0.02; 3], material, 8, 12)
        .unwrap();
    assert_eq!(rt.sync_live_assets(&mut doc), 0);
    doc.rollback_transaction().unwrap();
    assert_eq!(rt.sync_live_assets(&mut doc), 0);
    close(rt.entities[&id].mass_kg, 0.0003375, 1e-15);
}

#[test]
fn near_endpoint_impacts_still_resolve_in_the_same_tick() {
    let mut doc = LiveDocument::new();
    let body = study(&mut doc, "runner", [500., 60., 80.], 2500., 0.5);
    let dt = f64::from(FIXED_DT);
    let end = dt - 0.25e-6;
    for gap in [1e-7, (50. + 9.81 * end) * end] {
        let mut play =
            StudyLevel::spawn(&doc, &scene(), &body, [0., 0.04 + gap, 1.], -300.).unwrap();
        play.step(&doc, &InputState::default()).unwrap();
        close(play.entity().vel[1], 0.5 * (50. + 9.81 * dt), 1e-6);
        assert!(play.entity().pos[1] >= 0.04);
    }
}

#[test]
fn centered_drop_stays_level_and_settles_after_secondary_impacts() {
    let mut doc = LiveDocument::new();
    let part = study(&mut doc, "drop", [1600., 150., 200.], 2400., 0.27);
    let mut play = StudyLevel::spawn(&doc, &scene(), &part, [2.25, 1.85, 6.5], -91.).unwrap();
    let orientation = play.body().orientation;
    let mut impacts = 0;
    for tick in 1..=240 {
        let incoming = play.body().linear_velocity.y;
        play.step(&doc, &InputState::default()).unwrap();
        let body = play.body();
        if incoming < 0. && body.linear_velocity.y > 0. {
            impacts += 1;
        }
        let bottom = body.world_aabb(1e6).min.y;
        assert!(bottom >= -1e-6, "tick {tick} lower face at {bottom}");
        if tick >= 90 {
            close(body.position.y, 0.1, 1e-8);
            close(body.linear_velocity.y, 0., 1e-8);
            assert_eq!(body.orientation, orientation);
            assert_eq!(body.angular_velocity, rigid_body::Vec3::ZERO);
            assert_eq!(play.entity().pos, [2.25, 0.1, 6.5]);
        }
    }
    assert!(impacts >= 2, "expected multiple resolved rebounds");
}
