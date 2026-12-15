//! G01: separate asset delivery from visible output. Run with --nocapture for pixel counts.
use asset_db::{AssetId, AssetKind, fnv1a_64};
use game_runtime::play::PlayableGame;
use std::collections::BTreeMap;

const W: usize = 640;
const H: usize = 360;
const PLAYER: [usize; 4] = [288, 180, 352, 222];
const CRYSTAL: [usize; 4] = [300, 80, 340, 176];

fn frame(game: &mut PlayableGame) -> Vec<u8> {
    let mut bgra = vec![0; W * H * 4];
    game.render_frame(&mut bgra, W, H);
    bgra
}

fn changed(a: &[u8], b: &[u8], [x0, y0, x1, y1]: [usize; 4]) -> usize {
    (y0..y1)
        .map(|y| {
            let row = (y * W + x0) * 4..(y * W + x1) * 4;
            a[row.clone()]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b[row].as_chunks::<4>().0)
                .filter(|(left, right)| left != right)
                .count()
        })
        .sum()
}

fn publish(game: &mut PlayableGame, rgba: [u8; 4]) -> AssetId {
    game.live_doc.db.upsert(
        "textures://hero/painted_albedo.png",
        AssetKind::Texture,
        rgba.repeat(64 * 64),
        BTreeMap::from([
            ("width".into(), "64".into()),
            ("height".into(), "64".into()),
            ("format".into(), "rgba8".into()),
        ]),
    )
}

#[test]
fn live_texture_metadata_reaches_only_the_bound_entity_and_frame_probe_detects_armor() {
    let mut game = PlayableGame::new();
    let player = game.player_entity_id;
    let crystal = game.crystals[0].entity_id;
    let unrelated = game.world.entities[&crystal].clone();
    let red = [240, 16, 24, 255];
    let blue = [8, 40, 220, 255];
    let id = publish(&mut game, red);
    // Manual binding for this probe only. The default player starts with a mesh ID.
    game.world.entities.get_mut(&player).unwrap().asset_id = Some(id);
    assert_ne!(unrelated.asset_id, Some(id));
    assert_eq!(game.world.sync_live_assets(&mut game.live_doc), 1);
    let first = game.world.entities[&player].clone();
    assert_eq!(first.asset_hash, fnv1a_64(&red.repeat(64 * 64)));
    let before = frame(&mut game);

    // No simulation steps. Two independent visibility changes locate the measured regions.
    game.invuln_timer = 1.0;
    let flash = frame(&mut game);
    game.invuln_timer = 0.0;
    game.crystals[0].collected = true;
    let hidden = frame(&mut game);
    game.crystals[0].collected = false;
    assert_eq!(changed(&before, &frame(&mut game), [0, 0, W, H]), 0);
    let armor_pixels = changed(&before, &flash, PLAYER);
    let crystal_pixels = changed(&before, &hidden, CRYSTAL);
    println!("flash={armor_pixels} hidden_crystal={crystal_pixels}");
    assert!(armor_pixels > 0, "armor flash missing from player crop");
    assert!(
        crystal_pixels > 0,
        "first crystal missing from control crop"
    );
    assert_eq!(changed(&before, &flash, CRYSTAL), 0);
    assert_eq!(changed(&before, &hidden, PLAYER), 0);

    assert_eq!(publish(&mut game, blue), id);
    assert_eq!(game.world.sync_live_assets(&mut game.live_doc), 1);
    let second = &game.world.entities[&player];
    assert_eq!(second.asset_id, Some(id));
    assert_eq!(second.asset_version, first.asset_version + 1);
    assert_eq!(second.asset_hash, fnv1a_64(&blue.repeat(64 * 64)));
    assert_ne!(second.asset_hash, first.asset_hash);
    assert_eq!(game.world.entities[&crystal], unrelated);
    assert_eq!(game.world.sync_live_assets(&mut game.live_doc), 0);

    let after = frame(&mut game);
    let edited = changed(&before, &after, PLAYER);
    let other = changed(&before, &after, CRYSTAL);
    assert_eq!(other, 0, "editing the player changed a different entity");
    // Report the open G02 requirement separately from the successful metadata checks.
    println!(
        "asset={id:?} player={player} crystal={crystal} player_pixels={edited} crystal_pixels={other} frame_pixels={}",
        changed(&before, &after, [0, 0, W, H])
    );
}
