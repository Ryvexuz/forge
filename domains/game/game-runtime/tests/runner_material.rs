//! Freeze the G01 camera. BGRA player and crystal crops are disjoint and calibrated
//! by the armor flash and crystal visibility controls in material_binding.rs.
use asset_db::{AssetId, AssetKind, sha256_hex};
use game_runtime::play::{PlayableGame, RunnerMaterial};
use live_link::LiveDocument;
use std::{collections::BTreeMap, sync::Arc};

const W: usize = 640;
const H: usize = 360;
const PLAYER: [usize; 4] = [288, 180, 352, 222];
const CRYSTAL: [usize; 4] = [300, 80, 340, 176];
const SOURCE: &str = "textures://hero/painted_albedo.png";
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn layout() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("format".into(), "rgba8".into()),
        ("width".into(), "64".into()),
        ("height".into(), "64".into()),
    ])
}
fn publish(doc: &mut LiveDocument, pixels: &[u8]) -> AssetId {
    doc.db
        .upsert(SOURCE, AssetKind::Texture, pixels.to_vec(), layout())
}
fn draw(
    game: &mut PlayableGame,
    doc: &mut LiveDocument,
    generation: u64,
    version: u64,
) -> (Arc<RunnerMaterial>, Vec<u8>) {
    let mut out = vec![0; W * H * 4];
    let material = game
        .render_with_document(doc, generation, &mut out, W, H)
        .unwrap();
    let record = doc.db.get_by_uri(SOURCE).unwrap();
    assert_eq!(material.generation(), generation);
    assert_eq!(material.revision().id, record.id);
    assert_eq!(material.revision().version, version);
    assert_eq!(
        material.revision().payload_sha256,
        sha256_hex(&record.payload)
    );
    println!(
        "generation={generation} version={version} pixels={} frame={}",
        material.revision().payload_sha256,
        sha256_hex(&out)
    );
    (material, out)
}

fn changes(a: &[u8], b: &[u8], [x0, y0, x1, y1]: [usize; 4]) -> usize {
    (y0..y1)
        .map(|y| {
            let row = 4 * (W * y + x0)..4 * (W * y + x1);
            a[row.clone()]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b[row].as_chunks::<4>().0)
                .filter(|(l, r)| l != r)
                .count()
        })
        .sum()
}
fn compare(a: &[u8], b: &[u8]) -> usize {
    let player = changes(a, b, PLAYER);
    let crystal = changes(a, b, CRYSTAL);
    let total = changes(a, b, [0, 0, W, H]);
    println!("player={player} crystal={crystal} full={total}");
    assert!(player > 0, "edited UVs did not reach the visible armor");
    assert_eq!(crystal, 0);
    assert_eq!(player, total);
    player
}
fn dab(u: f32) -> Vec<u8> {
    let mut rgba = RED.repeat(64 * 64);
    for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let dx = (i % 64) as f32 - u;
        let dy = (i / 64) as f32 - 31.5;
        if dx * dx + dy * dy <= 16. {
            pixel.copy_from_slice(&BLUE);
        }
    }
    assert_eq!(
        rgba.as_chunks::<4>()
            .0
            .iter()
            .filter(|&&px| px == BLUE)
            .count(),
        52
    );
    rgba
}

#[test]
fn embedded_preview_omits_standalone_hud_and_keeps_the_same_runner() {
    let mut game = PlayableGame::new();
    let mut doc = LiveDocument::new();
    publish(&mut doc, &RED.repeat(64 * 64));
    let (pin, standalone) = draw(&mut game, &mut doc, 0, 1);
    let mut preview = vec![0; W * H * 4];
    let embedded = game
        .render_preview_with_document(&mut doc, 0, &mut preview, W, H)
        .unwrap();
    assert!(Arc::ptr_eq(&pin, &embedded));
    assert_eq!(changes(&standalone, &preview, PLAYER), 0);
    assert!(changes(&standalone, &preview, [16, H - 40, W - 16, H - 16]) > 0);
    let mut replay = vec![0; W * H * 4];
    game.render_prepared(&mut doc, 0, &pin, &mut replay, W, H)
        .unwrap();
    assert_eq!(changes(&standalone, &replay, [0, 0, W, H]), 0);
    publish(&mut doc, &dab(31.5));
    game.render_preview_with_document(&mut doc, 0, &mut replay, W, H)
        .unwrap();
    compare(&preview, &replay);
    let prior = replay.clone();
    doc.db.remove_by_uri(SOURCE).unwrap();
    assert!(
        game.render_preview_with_document(&mut doc, 0, &mut replay, W, H)
            .is_err()
    );
    assert_eq!(changes(&prior, &replay, [0, 0, W, H]), 0);
}

#[test]
fn spatial_paint_reaches_only_runner_and_survives_history_and_reload() {
    let mut game = PlayableGame::new();
    let mut doc = LiveDocument::new();
    let player = game.world.entities[&game.player_entity_id].clone();
    let crystal = game.world.entities[&game.crystals[0].entity_id].clone();
    let red = RED.repeat(64 * 64);
    let centered = dab(31.5);
    let id = publish(&mut doc, &red);
    let (old, a) = draw(&mut game, &mut doc, 0, 1);
    assert!(Arc::ptr_eq(
        &old,
        &game.prepare_runner_material(&mut doc, 0).unwrap()
    ));
    assert_eq!(publish(&mut doc, &centered), id);
    let mut untouched = a.clone();
    assert!(
        game.render_prepared(&mut doc, 0, &old, &mut untouched, W, H)
            .is_err()
    );
    assert_eq!(changes(&a, &untouched, [0, 0, W, H]), 0);
    let (saved, b) = draw(&mut game, &mut doc, 0, 2);
    let painted = compare(&a, &b);
    // Confirm actual texels, not an average color, tint, or version overlay.
    for (p, q) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| p != q)
    {
        assert!(p[2] > 0 && p[1] == 0 && p[0] == 0 && p[3] == 255);
        assert_eq!(*q, [p[2], 0, 0, 255]);
    }
    publish(&mut doc, &red);
    let (_, undo) = draw(&mut game, &mut doc, 0, 3);
    assert_eq!(changes(&a, &undo, [0, 0, W, H]), 0);
    publish(&mut doc, &centered);
    let (_, redo) = draw(&mut game, &mut doc, 0, 4);
    assert_eq!(changes(&b, &redo, [0, 0, W, H]), 0);
    publish(&mut doc, &dab(7.5));
    let (late, side) = draw(&mut game, &mut doc, 0, 5);
    compare(&a, &side);
    compare(&b, &side);
    publish(&mut doc, &BLUE.repeat(64 * 64));
    let (_, blue) = draw(&mut game, &mut doc, 0, 6);
    assert!(compare(&a, &blue) > painted);
    for ((p, q), r) in a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .zip(blue.as_chunks::<4>().0)
    {
        assert!(
            q == p || q == r,
            "local edit differs from both solid reference frames"
        );
    }
    doc.db.restore_source(saved.revision(), centered).unwrap();
    assert!(game.prepare_runner_material(&mut doc, 0).is_err());
    let (restored, b2) = draw(&mut game, &mut doc, 1, 2);
    assert!(!Arc::ptr_eq(&saved, &restored));
    assert_eq!(changes(&b, &b2, [0, 0, W, H]), 0);
    for failed in [&saved, &late] {
        assert!(
            game.render_prepared(&mut doc, 1, failed, &mut untouched, W, H)
                .is_err()
        );
    }
    assert!(
        game.render_prepared(&mut doc, 0, &saved, &mut untouched, W, H)
            .is_err()
    );
    assert_eq!(changes(&a, &untouched, [0, 0, W, H]), 0);
    game.render_prepared(&mut doc, 1, &restored, &mut untouched, W, H)
        .unwrap();
    assert_eq!(changes(&b, &untouched, [0, 0, W, H]), 0);
    assert_eq!(game.world.entities[&game.player_entity_id], player);
    assert_eq!(game.world.entities[&game.crystals[0].entity_id], crystal);
}

#[test]
fn reject_bad_source_recreation_and_invalid_output_without_publishing() {
    let mut doc = LiveDocument::new();
    let mut game = PlayableGame::new();
    let mut frame = vec![17; W * H * 4];
    let red = RED.repeat(64 * 64);
    assert!(
        game.render_with_document(&mut doc, 1, &mut frame, W, H)
            .is_err()
    );
    let id = publish(&mut doc, &red);
    let first = game.prepare_runner_material(&mut doc, 1).unwrap();
    assert!(
        game.render_with_document(&mut doc, 1, &mut frame, W, usize::MAX)
            .is_err()
    );
    for (key, value) in [
        ("format", "png"),
        ("width", "0"),
        ("width", &usize::MAX.to_string()),
        ("height", "65"),
        ("alpha", "premultiplied"),
        ("color_space", "linear"),
        ("origin", "bottom-left"),
    ] {
        let mut metadata = layout();
        metadata.insert(key.into(), value.into());
        doc.db
            .upsert(SOURCE, AssetKind::Texture, red.clone(), metadata);
        assert!(
            game.render_with_document(&mut doc, 1, &mut frame, W, H)
                .is_err(),
            "{key}={value}"
        );
    }
    doc.db
        .upsert(SOURCE, AssetKind::Mesh, red.clone(), layout());
    assert!(game.prepare_runner_material(&mut doc, 1).is_err());
    publish(&mut doc, &red[1..]);
    assert!(game.prepare_runner_material(&mut doc, 1).is_err());
    doc.db.remove_by_uri(SOURCE).unwrap();
    assert!(
        game.render_prepared(&mut doc, 1, &first, &mut frame, W, H)
            .is_err()
    );
    assert_ne!(publish(&mut doc, &red), id);
    assert!(
        game.render_with_document(&mut doc, 1, &mut frame, W, H)
            .is_err()
    );
    assert!(frame.iter().all(|&v| v == 17));
    let (new, _) = draw(&mut game, &mut doc, 2, 1);
    assert_ne!(new.revision().id, id);
}

#[test]
fn shared_document_rechecks_equal_versions_and_coalesces_notifications() {
    let mut game = PlayableGame::new();
    let mut doc = LiveDocument::new();
    let mut other = LiveDocument::new();
    let mut peer = PlayableGame::new();
    let red = RED.repeat(64 * 64);
    let blue = BLUE.repeat(64 * 64);
    let id = publish(&mut doc, &red);
    let first = game.prepare_runner_material(&mut doc, 0).unwrap();
    let pending = peer.prepare_runner_material(&mut doc, 0).unwrap();
    assert_eq!(publish(&mut other, &blue), id);
    let conflict = other.db.source_revision(id).unwrap();
    doc.db.restore_source(&conflict, blue.clone()).unwrap();
    // One view drains the notification. Both must reject a different digest
    // for the current version, even if the queue was empty on the second read.
    assert!(game.prepare_runner_material(&mut doc, 0).is_err());
    assert!(peer.prepare_runner_material(&mut doc, 0).is_err());
    doc.db
        .restore_source(first.revision(), red.clone())
        .unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &game.prepare_runner_material(&mut doc, 0).unwrap()
    ));
    publish(&mut doc, &blue);
    publish(&mut doc, &red);
    publish(&mut doc, &blue);
    let updated = game.prepare_runner_material(&mut doc, 0).unwrap();
    assert_eq!(updated.revision().version, 4);
    assert_eq!(updated.revision().payload_sha256, sha256_hex(&blue));
    assert!(Arc::ptr_eq(
        &updated,
        &game.prepare_runner_material(&mut doc, 0).unwrap()
    ));
    let peer_update = peer.prepare_runner_material(&mut doc, 0).unwrap();
    assert_eq!(peer_update.revision(), updated.revision());
    assert!(!Arc::ptr_eq(&peer_update, &pending));
}
