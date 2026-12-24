//! Third-person camera terrain occlusion avoidance, smooth recovery, and
//! deterministic replay across hills, steep terrain, ridges, and jumps.

use std::collections::BTreeMap;

use asset_db::AssetKind;
use game_runtime::play::{FIXED_DT, PlayableGame, builtin_campaign_levels};
use game_runtime::win32_game::InputState;
use game_runtime::{InputTape, playable_game_checksum};
use live_link::LiveDocument;
use live_link::level::{
    LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};

const WORLD_SIZE: f32 = 96.0;
const GRID_N: usize = 64;
const TARGET_HEIGHT: f32 = 1.55;
const TORSO_HEIGHT: f32 = 1.02;
fn expected_fov_rad() -> f32 {
    60.0_f32.to_radians()
}

const PROBE_W: usize = 320;
const PROBE_H: usize = 180;
const HERO_TEX_URI: &str = "textures://hero/painted_albedo.png";
const RED_RGBA: [u8; 4] = [255, 0, 0, 255];
const BLUE_RGBA: [u8; 4] = [0, 0, 255, 255];

struct RunnerVisibilityProbe {
    doc: LiveDocument,
    buf_a: Vec<u8>,
    buf_b: Vec<u8>,
}

impl RunnerVisibilityProbe {
    fn new() -> Self {
        Self {
            doc: LiveDocument::new(),
            buf_a: vec![0_u8; PROBE_W * PROBE_H * 4],
            buf_b: vec![0_u8; PROBE_W * PROBE_H * 4],
        }
    }

    /// Renders the runner with two distinct armor colors and returns the count
    /// of Z-buffer-visible runner armor pixels in the frame.
    fn visible_runner_pixels(&mut self, game: &mut PlayableGame) -> usize {
        let meta = BTreeMap::from([
            ("format".to_string(), "rgba8".to_string()),
            ("width".to_string(), "16".to_string()),
            ("height".to_string(), "16".to_string()),
        ]);
        self.doc.db.upsert(
            HERO_TEX_URI,
            AssetKind::Texture,
            RED_RGBA.repeat(16 * 16),
            meta.clone(),
        );
        game.render_preview_with_document(&mut self.doc, 0, &mut self.buf_a, PROBE_W, PROBE_H)
            .expect("render red runner probe");

        self.doc.db.upsert(
            HERO_TEX_URI,
            AssetKind::Texture,
            BLUE_RGBA.repeat(16 * 16),
            meta,
        );
        game.render_preview_with_document(&mut self.doc, 0, &mut self.buf_b, PROBE_W, PROBE_H)
            .expect("render blue runner probe");

        self.buf_a
            .as_chunks::<4>()
            .0
            .iter()
            .zip(self.buf_b.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count()
    }
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn camera_target(game: &PlayableGame) -> [f32; 3] {
    [
        game.player_pos[0],
        game.player_pos[1] + TARGET_HEIGHT,
        game.player_pos[2],
    ]
}

/// Checks every sightline and framing invariant on the current camera state:
/// finite coordinates, ground clearance at the eye, unobstructed torso and head
/// sightlines over the terrain heightfield, safe distance, no gimbal flip, and
/// unchanged 60-degree vertical FOV.
fn assert_camera_clear_and_valid(game: &PlayableGame, label: &str) {
    assert!(
        game.cam_eye.iter().all(|v| v.is_finite()),
        "{label}: non-finite cam_eye {:?}",
        game.cam_eye
    );

    let view = game.camera_view(640, 360);
    assert!(
        (view.fov_y_rad - expected_fov_rad()).abs() < 1e-6,
        "{label}: FOV changed from 60 deg (got {} rad)",
        view.fov_y_rad
    );
    assert!(
        view.forward[1].abs() < 0.96,
        "{label}: camera forward too vertical ({:?}), risking basis flip",
        view.forward
    );

    let target = camera_target(game);
    let cam_dist = dist3(game.cam_eye, target);
    assert!(
        cam_dist >= 1.8,
        "{label}: camera too close to player ({cam_dist:.3} m)"
    );

    let eye_ground = game.terrain_height_at(game.cam_eye[0], game.cam_eye[2]);
    let eye_clear = game.cam_eye[1] - eye_ground;
    assert!(
        eye_clear >= 1.15,
        "{label}: camera eye below clearance floor (eye_y={:.3}, ground={:.3}, clear={:.3})",
        game.cam_eye[1],
        eye_ground,
        eye_clear
    );

    let torso_y = game.player_pos[1] + TORSO_HEIGHT;
    let dx = game.cam_eye[0] - game.player_pos[0];
    let dz = game.cam_eye[2] - game.player_pos[2];
    let horiz = dx.hypot(dz);

    const SAMPLES: usize = 48;
    for k in 1..=SAMPLES {
        let u = k as f32 / SAMPLES as f32;
        if u * horiz < 0.45 {
            continue;
        }
        let sx = game.player_pos[0] + dx * u;
        let sz = game.player_pos[2] + dz * u;
        let g = game.terrain_height_at(sx, sz);
        let torso_ray_y = torso_y + (game.cam_eye[1] - torso_y) * u;
        let head_ray_y = target[1] + (game.cam_eye[1] - target[1]) * u;
        assert!(
            torso_ray_y > g + 0.15,
            "{label}: terrain occludes torso sightline at u={u:.3} (ray_y={torso_ray_y:.3}, ground={g:.3})"
        );
        assert!(
            head_ray_y > g + 0.30,
            "{label}: terrain occludes head sightline at u={u:.3} (ray_y={head_ray_y:.3}, ground={g:.3})"
        );
    }
}

fn flat_level(name: &str, spawn: [f32; 3], crystal: [f32; 3]) -> PlayableLevel {
    let vx = GRID_N + 1;
    let mut lvl = PlayableLevel::new(name);
    lvl.terrain_world_size = WORLD_SIZE;
    lvl.terrain_height_scale = 10.0;
    lvl.player_spawn = spawn;
    lvl.heightfield = Some(TerrainHeightfield {
        ncols: vx,
        nrows: vx,
        heights: vec![0.0; vx * vx],
    });
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "crystal_goal".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: crystal,
        yaw: 0.0,
        speed: 0.0,
    });
    lvl.entities.push(LevelEntity {
        id: 2,
        name: "drone_corner".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [40.0, 0.0, 40.0],
        yaw: 0.0,
        speed: 3.5,
    });
    lvl
}

#[test]
fn ridge_occlusion_avoids_terrain_blocking_and_keeps_runner_rendered() {
    // Build a 7 m ridge centered along z = 0 on an otherwise flat field.
    // Spawn just past the ridge at z = -5 facing -Z (toward crystal at z = -28)
    // so the ridge sits directly between the player and the nominal camera eye.
    let vx = GRID_N + 1;
    let cell = WORLD_SIZE / GRID_N as f32;
    let half = WORLD_SIZE * 0.5;
    let mut heights = Vec::with_capacity(vx * vx);
    for iz in 0..vx {
        let z = iz as f32 * cell - half;
        for _ix in 0..vx {
            let d = z.abs() / 4.5;
            let h = if d < 1.0 {
                let u = 1.0 - d * d;
                7.0 * u * u
            } else {
                0.0
            };
            heights.push(h);
        }
    }

    let mut lvl = flat_level("ridge_occlusion", [0.0, 0.0, -5.0], [0.0, 0.0, -28.0]);
    lvl.heightfield = Some(TerrainHeightfield {
        ncols: vx,
        nrows: vx,
        heights,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    let mut probe = RunnerVisibilityProbe::new();

    // Even at tick 0 right behind the ridge, the camera avoids terrain occlusion
    // and the runner is actually visible in the Z-buffered render.
    assert_camera_clear_and_valid(&game, "ridge tick 0");
    let spawn_dist = dist3(game.cam_eye, camera_target(&game));
    assert!(
        spawn_dist < 6.0,
        "expected camera to pull in before the ridge at spawn, got dist={spawn_dist:.2}"
    );
    let spawn_px = probe.visible_runner_pixels(&mut game);
    assert!(
        spawn_px > 20,
        "expected visible runner pixels at ridge spawn, got {spawn_px}"
    );

    // Walk forward away from the ridge into open flat ground and let the camera recover.
    let walk = InputState {
        forward: true,
        ..InputState::default()
    };
    let idle = InputState::default();
    for tick in 0..160 {
        let input = if tick < 75 { &walk } else { &idle };
        game.step(input, FIXED_DT);
        assert_camera_clear_and_valid(&game, &format!("ridge tick {}", tick + 1));
        if tick == 10 || tick == 30 || tick == 159 {
            let px = probe.visible_runner_pixels(&mut game);
            assert!(
                px > 10,
                "runner occluded in render at ridge tick {tick}: visible_px={px}"
            );
        }
    }

    let final_dist = dist3(game.cam_eye, camera_target(&game));
    assert!(
        final_dist > 9.0,
        "expected camera to recover to full distance after clearing ridge, got {final_dist:.2}"
    );
}

#[test]
fn steep_terrain_and_jumps_keep_player_visible_without_clipping() {
    // Steep ramp DEM (+X uphill, -X downhill, ny < 0.65).
    // Spawn at x = 14 facing downhill (-X toward crystal at x = -28) so the steep
    // uphill slope rises directly behind the camera.
    let dem_asc = "\
ncols 5
nrows 5
xllcorner 0.0
yllcorner 0.0
cellsize 24.0
NODATA_value -9999
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
0.0 25.0 50.0 75.0 100.0
";
    let mut lvl = PlayableLevel::from_esri_ascii_dem("steep_cam_test", dem_asc, WORLD_SIZE, 120.0)
        .expect("parse steep ramp DEM");
    lvl.player_spawn = [14.0, 0.0, 0.0];
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "downhill_crystal".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [-28.0, 0.0, 0.0],
        yaw: 0.0,
        speed: 0.0,
    });
    lvl.entities.push(LevelEntity {
        id: 2,
        name: "drone_corner".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [40.0, 0.0, 40.0],
        yaw: 0.0,
        speed: 3.5,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    let mut probe = RunnerVisibilityProbe::new();

    let n = game.terrain_normal_at(game.player_pos[0], game.player_pos[2]);
    assert!(
        n[1] < 0.65,
        "expected steep terrain ny < 0.65, got {}",
        n[1]
    );
    assert_camera_clear_and_valid(&game, "steep spawn");
    assert!(
        probe.visible_runner_pixels(&mut game) > 20,
        "runner must be rendered clearly at steep spawn"
    );

    let mut airborne_ticks = 0usize;
    let mut checked_airborne_render = false;
    for tick in 0..150 {
        let input = InputState {
            forward: tick < 110,
            jump: tick == 15 || tick == 75,
            mouse_dx: if tick == 100 { 0.8 } else { 0.0 },
            ..InputState::default()
        };
        game.step(&input, FIXED_DT);
        assert_camera_clear_and_valid(&game, &format!("steep tick {}", tick + 1));

        if !game.grounded {
            airborne_ticks += 1;
            if !checked_airborne_render && game.player_vel[1] < 1.0 && game.player_vel[1] > -1.0 {
                let px = probe.visible_runner_pixels(&mut game);
                assert!(
                    px > 10,
                    "runner must remain visible near jump apex on steep terrain, got {px} px"
                );
                checked_airborne_render = true;
            }
        }
    }

    assert!(
        airborne_ticks >= 20,
        "expected substantial jump airtime on steep terrain, got {airborne_ticks} ticks"
    );
    assert!(
        checked_airborne_render,
        "expected to probe rendered visibility near jump apex"
    );
}

#[test]
fn smooth_camera_recovery_after_hill_occlusion_avoids_snapping() {
    // Flat ground at spawn (0, 0) with a 10 m hill sculpted directly behind at +Z
    // (radius 6.5 < 7.5 so spawn itself is completely flat and stationary).
    let mut lvl = flat_level("smooth_recovery", [0.0, 0.0, 0.0], [0.0, 0.0, -24.0]);
    lvl.sculpt_stamps.push(SculptStamp {
        center: [0.0, 0.0, 7.5],
        radius: 6.5,
        delta_y: 10.0,
    });

    let mut game = PlayableGame::from_level(Some(&lvl), false);
    assert!(
        game.terrain_height_at(0.0, 0.0).abs() < 1e-4,
        "spawn should remain flat"
    );
    assert_camera_clear_and_valid(&game, "occluded spawn");

    let pitch = 0.24_f32;
    let nominal_dist = ((9.2 * pitch.cos()).powi(2) + (9.2 * pitch.sin() + 1.8).powi(2)).sqrt();
    let occluded_dist = dist3(game.cam_eye, camera_target(&game));
    assert!(
        occluded_dist < nominal_dist - 4.0,
        "expected hill behind spawn to shorten camera significantly: occluded={occluded_dist:.2}, nominal={nominal_dist:.2}"
    );

    // Rotate 180 degrees so the camera now looks from flat open ground (-Z) toward +Z.
    let turn = InputState {
        mouse_dx: std::f32::consts::PI,
        ..InputState::default()
    };
    game.step(&turn, FIXED_DT);
    assert_camera_clear_and_valid(&game, "recovery tick 0");
    let first_recovery_dist = dist3(game.cam_eye, camera_target(&game));
    assert!(
        first_recovery_dist < nominal_dist - 2.0,
        "camera snapped straight back to nominal distance on first clear tick: {first_recovery_dist:.2} vs {nominal_dist:.2}"
    );

    // Idle for 90 ticks: camera should glide smoothly and monotonically back to nominal distance.
    let idle = InputState::default();
    let mut prev_dist = first_recovery_dist;
    let mut prev_eye = game.cam_eye;
    let mut max_step = 0.0_f32;

    for tick in 1..90 {
        game.step(&idle, FIXED_DT);
        assert_camera_clear_and_valid(&game, &format!("recovery tick {tick}"));
        let d = dist3(game.cam_eye, camera_target(&game));
        assert!(
            d >= prev_dist - 1e-4,
            "recovery distance regressed at tick {tick}: prev={prev_dist:.4}, cur={d:.4}"
        );
        max_step = max_step.max(dist3(game.cam_eye, prev_eye));
        prev_dist = d;
        prev_eye = game.cam_eye;
    }

    assert!(
        max_step < 0.65,
        "expected smooth per-tick camera recovery without pops, max_step={max_step:.3}"
    );
    assert!(
        (prev_dist - nominal_dist).abs() < 0.20,
        "expected camera to recover to nominal distance {nominal_dist:.2}, ended at {prev_dist:.2}"
    );
}

#[test]
fn camera_controls_pitch_bounds_and_fov_are_preserved() {
    let mut game = PlayableGame::new();
    let start_yaw = game.cam_yaw;

    let left = InputState {
        cam_left: true,
        ..InputState::default()
    };
    game.step(&left, FIXED_DT);
    assert!(
        (game.cam_yaw - (start_yaw - 1.8 * FIXED_DT)).abs() < 1e-6,
        "cam_left yaw delta changed"
    );

    let right = InputState {
        cam_right: true,
        mouse_dx: 0.25,
        mouse_dy: 2.0,
        ..InputState::default()
    };
    let yaw_before = game.cam_yaw;
    game.step(&right, FIXED_DT);
    assert!(
        (game.cam_yaw - (yaw_before + 1.8 * FIXED_DT + 0.25)).abs() < 1e-6,
        "cam_right + mouse_dx yaw delta changed"
    );
    assert!(
        (game.cam_pitch - 0.72).abs() < 1e-6,
        "upper pitch clamp should remain 0.72, got {}",
        game.cam_pitch
    );
    assert!(
        (game.camera_view(1280, 720).fov_y_rad - expected_fov_rad()).abs() < 1e-6,
        "FOV must remain 60 deg at upper pitch clamp"
    );

    let down = InputState {
        mouse_dy: -5.0,
        ..InputState::default()
    };
    game.step(&down, FIXED_DT);
    assert!(
        (game.cam_pitch - (-0.10)).abs() < 1e-6,
        "lower pitch clamp should remain -0.10, got {}",
        game.cam_pitch
    );
    assert!(
        (game.camera_view(1280, 720).fov_y_rad - expected_fov_rad()).abs() < 1e-6,
        "FOV must remain 60 deg at lower pitch clamp"
    );
}

#[test]
fn unobstructed_default_spawn_preserves_baseline_camera_framing() {
    let game = PlayableGame::new();
    let target = camera_target(&game);
    let (sy, cy) = game.cam_yaw.sin_cos();
    let (sp, cp) = game.cam_pitch.sin_cos();
    let expected_eye = [
        target[0] - sy * cp * 9.2,
        target[1] + sp * 9.2 + 1.8,
        target[2] + cy * cp * 9.2,
    ];
    assert_eq!(
        game.cam_eye.map(f32::to_bits),
        expected_eye.map(f32::to_bits),
        "unobstructed default spawn camera must preserve baseline framing bit-for-bit"
    );
    assert_camera_clear_and_valid(&game, "default spawn");
}

#[test]
fn camera_occlusion_and_recovery_replay_deterministically_across_hills_and_jumps() {
    let levels = builtin_campaign_levels();
    let level = &levels[0];

    let frames: Vec<InputState> = (0..180)
        .map(|i| InputState {
            forward: i % 40 < 32,
            left: (25..45).contains(&i),
            right: (95..120).contains(&i),
            sprint: i % 3 != 0,
            jump: i == 18 || i == 64 || i == 112 || i == 148,
            cam_left: (50..65).contains(&i),
            cam_right: (130..145).contains(&i),
            mouse_dx: if i == 40 {
                1.4
            } else if i == 100 {
                -2.2
            } else {
                0.0
            },
            mouse_dy: if i == 30 {
                -0.25
            } else if i == 90 {
                0.35
            } else {
                0.0
            },
            ..InputState::default()
        })
        .collect();

    let mut recorder = PlayableGame::from_level(Some(level), false);
    let mut rec_eyes = Vec::with_capacity(frames.len());
    let tape = InputTape::record(&mut recorder, FIXED_DT, frames.clone()).expect("record tape");

    let mut fresh = PlayableGame::from_level(Some(level), false);
    for (idx, frame) in frames.iter().enumerate() {
        fresh.step(frame, FIXED_DT);
        assert_camera_clear_and_valid(&fresh, &format!("campaign replay tick {idx}"));
        rec_eyes.push(fresh.cam_eye.map(f32::to_bits));
    }
    assert_eq!(
        playable_game_checksum(&fresh),
        tape.expected_final_checksum,
        "step-by-step run must match recorded InputTape checksum"
    );

    // Resetting and replaying the serialized tape must produce bit-identical state.
    fresh.reset();
    let encoded = tape.encode_text().expect("encode tape");
    let decoded = InputTape::decode_text(&encoded).expect("decode tape");
    let final_sum = decoded
        .verify_on_game(&mut fresh)
        .expect("deterministic tape replay after reset");
    assert_eq!(final_sum, tape.expected_final_checksum);
    assert_eq!(fresh.cam_eye.map(f32::to_bits), *rec_eyes.last().unwrap());
}
