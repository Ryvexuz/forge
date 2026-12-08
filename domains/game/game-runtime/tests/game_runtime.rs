use std::collections::BTreeMap;

use asset_db::AssetKind;
use game_runtime::{GameAudioEngine, GameAudioKind, GameRuntime, NavGrid, SpatialAudioEvent};
use live_link::{LiveDocument, MaterialSpec};

#[test]
fn portable_bundle_runs_deterministically_on_fresh_runtime() {
    let mut rt = GameRuntime::new(NavGrid::new(8, 8, 1.0));
    rt.nav.set_blocked(3, 3, true);
    let e = rt.spawn_entity("crate", [1.0, 10.0, 0.0], [2.0, 0.0, 0.0], 25.0, 0.5, None);

    let bundle = rt.pack_portable_bundle();
    let mut pc_b = GameRuntime::unpack_portable_bundle(&bundle).expect("valid standalone bundle");

    for _ in 0..120 {
        rt.step_fixed(1.0 / 60.0);
        pc_b.step_fixed(1.0 / 60.0);
    }

    assert_eq!(rt.state_checksum(), pc_b.state_checksum());
    assert!((pc_b.entities[&e].pos[0] - 5.0).abs() < 1e-6);

    // Tampered bundle checksum rejected cleanly.
    let mut corrupt = bundle;
    corrupt[10] ^= 0xFF;
    assert!(GameRuntime::unpack_portable_bundle(&corrupt).is_err());
}

#[test]
fn live_asset_edits_sync_into_running_game() {
    let mut doc = LiveDocument::new();
    let mut rt = GameRuntime::new(NavGrid::new(8, 8, 1.0));
    rt.bind_live_document(&mut doc, "game-runtime");

    let tex = doc.db.upsert("tex/hero.png", AssetKind::Texture, vec![1, 2, 3], BTreeMap::new());
    let ent = rt.spawn_entity("hero", [0.0, 0.0, 0.0], [0.0; 3], 70.0, 0.1, Some(tex));
    assert_eq!(rt.sync_live_assets(&mut doc), 1);

    doc.db.upsert("tex/hero.png", AssetKind::Texture, vec![9, 8, 7, 6], BTreeMap::new());
    let synced = rt.sync_live_assets(&mut doc);
    assert_eq!(synced, 1);
    assert_eq!(rt.entities[&ent].asset_version, 2);
}

#[test]
fn navmesh_astar_finds_obstacle_free_path() {
    let mut nav = NavGrid::new(6, 6, 1.0);
    for r in 0..5 {
        nav.set_blocked(2, r, true);
    }
    let path = nav.astar_path((0, 0), (4, 0)).expect("detour exists via r=5");
    assert_eq!(path.first().copied(), Some((0, 0)));
    assert_eq!(path.last().copied(), Some((4, 0)));
    assert!(path.iter().all(|&(c, r)| !nav.is_blocked(c, r)));

    nav.set_blocked(2, 5, true);
    assert!(nav.astar_path((0, 0), (4, 0)).is_none());
}

#[test]
fn delta_replication_syncs_client_runtime() {
    let mut server = GameRuntime::default();
    let mut client = GameRuntime::default();
    let e_srv = server.spawn_entity("ball", [0.0, 5.0, 0.0], [1.5, 0.0, 0.0], 2.0, 0.8, None);
    let e_cli = client.spawn_entity("ball", [0.0, 5.0, 0.0], [1.5, 0.0, 0.0], 2.0, 0.8, None);
    assert_eq!(e_srv, e_cli);

    let baseline = server.clone();
    for _ in 0..20 {
        server.step_fixed(1.0 / 60.0);
    }
    let delta = server.diff_delta(&baseline);
    client.apply_delta(&delta);
    assert_eq!(server.state_checksum(), client.state_checksum());
}

#[test]
fn live_link_cad_part_spawns_with_mass_and_restitution_intact() {
    let mut doc = LiveDocument::new();
    doc.publish_cad_part("plate", [1.0, 0.2, 0.5], MaterialSpec::aluminum_6061(), 24, 12)
        .unwrap();
    let mut rt = GameRuntime::default();
    let eid = rt.spawn_from_live_link(&doc, "plate", "plate_body", [0.0, 2.0, 0.0]).unwrap();
    let expected_mass = 1.0 * 0.2 * 0.5 * 2700.0;
    assert!((rt.entities[&eid].mass_kg - expected_mass).abs() < 1e-9);
    assert!((rt.entities[&eid].restitution - 0.30).abs() < 1e-9);
}

#[test]
fn spatial_audio_engine_distance_attenuation_and_stereo_pan_asymmetry() {
    // Verify exact distance attenuation 1 / (1 + 0.08 * dist) and stereo pan dot(to_src, cam_right)
    let (atten_near, pan_left) =
        GameAudioEngine::compute_spatial_gain_pan([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [-10.0, 0.0, 0.0]);
    assert!((atten_near - 1.0 / 1.8).abs() < 1e-5);
    assert!((pan_left - (-1.0)).abs() < 1e-5);

    let (atten_far, pan_right) =
        GameAudioEngine::compute_spatial_gain_pan([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [25.0, 0.0, 0.0]);
    assert!((atten_far - 1.0 / 3.0).abs() < 1e-5);
    assert!((pan_right - 1.0).abs() < 1e-5);
    assert!(atten_near > atten_far);

    // Hard-left pan -> energy exclusively in Left channel (even indices)
    let mut eng_left = GameAudioEngine::new();
    eng_left.set_listener([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    eng_left.emit(0, GameAudioKind::CrystalPickup, [-8.0, 0.0, 0.0], 1.0);
    let pcm_l = eng_left.mix_pcm16_block(48_000, 512);
    assert_eq!(pcm_l.len(), 512 * 2);
    let l_energy_left: i64 = pcm_l.iter().step_by(2).map(|&s| i64::from(s).abs()).sum();
    let r_energy_left: i64 = pcm_l.iter().skip(1).step_by(2).map(|&s| i64::from(s).abs()).sum();
    assert!(l_energy_left > 10_000, "expected strong left channel, got {l_energy_left}");
    assert_eq!(r_energy_left, 0, "expected zero bleed into right channel on hard-left pan");

    // Hard-right pan -> energy exclusively in Right channel (odd indices)
    let mut eng_right = GameAudioEngine::new();
    eng_right.set_listener([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    eng_right.emit(0, GameAudioKind::CrystalPickup, [8.0, 0.0, 0.0], 1.0);
    let pcm_r = eng_right.mix_pcm16_block(48_000, 512);
    assert_eq!(pcm_r.len(), 512 * 2);
    let l_energy_right: i64 = pcm_r.iter().step_by(2).map(|&s| i64::from(s).abs()).sum();
    let r_energy_right: i64 = pcm_r.iter().skip(1).step_by(2).map(|&s| i64::from(s).abs()).sum();
    assert_eq!(l_energy_right, 0, "expected zero bleed into left channel on hard-right pan");
    assert!(r_energy_right > 10_000, "expected strong right channel, got {r_energy_right}");

    // Center pan -> symmetric L == R and distance scaling reduces amplitude
    let mut eng_center_near = GameAudioEngine::new();
    eng_center_near.push_event(SpatialAudioEvent {
        tick: 0,
        kind: GameAudioKind::DroneAlert,
        world_pos: [0.0, 0.0, -5.0],
        gain: 1.0 / (1.0 + 0.08 * 5.0),
        pan: 0.0,
        freq_hz: 540.0,
    });
    let pcm_c = eng_center_near.mix_pcm16_block(48_000, 256);
    let (pairs, rem) = pcm_c.as_chunks::<2>();
    assert!(rem.is_empty());
    for pair in pairs {
        assert_eq!(pair[0], pair[1], "center-panned stereo channels must match");
    }
}
