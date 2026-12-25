//! BSLEVEL 1 preserves legacy stroke replay. New strokes must be representable
//! without moving any out-of-band elevation farther than the brush itself.

use crate::scratch;

use adaptive_geom::{MutableClusterGrid, SourceMesh};
use desktop_studio::{
    DesktopStudioApp, SculptBrush, StudioDoc,
    sculpt::{
        TERRAIN_HEIGHT_SCALE, TERRAIN_NX, TERRAIN_NZ, TERRAIN_WORLD_SIZE, apply_brush_at_world,
    },
};
use game_runtime::play::PlayableGame;
use live_link::level::{MAX_LEVEL_STAMPS, PlayableLevel, SculptStamp, TerrainHeightfield};
use std::{fs, path::PathBuf};

const SIDE: usize = TERRAIN_NX + 1;
const COUNT: usize = SIDE * (TERRAIN_NZ + 1);
const CENTER: usize = SIDE * (TERRAIN_NZ / 2) + TERRAIN_NX / 2;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "high-elevation",
        ))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn level(heights: Vec<f32>) -> PlayableLevel {
    let mut level = PlayableLevel::new("elevation");
    level.terrain_height_scale = TERRAIN_HEIGHT_SCALE;
    level.terrain_world_size = TERRAIN_WORLD_SIZE;
    level.heightfield = Some(TerrainHeightfield {
        ncols: SIDE,
        nrows: TERRAIN_NZ + 1,
        heights,
    });
    level
}

fn close(a: f32, b: f32, tol: f32) {
    assert!((a - b).abs() <= tol, "{a} vs {b} ± {tol}");
}

fn group_errors(grid: &MutableClusterGrid) -> Vec<f32> {
    grid.dag.groups.iter().map(|g| g.parent_error).collect()
}

// Exercise the public world-space brush at exact vertex coordinates. The
// separate caller-owned buffers catch partial writes even before a grid refit.
fn stroke(
    heights: &[f32],
    x: f32,
    z: f32,
    raise: bool,
    accepted: bool,
) -> (MutableClusterGrid, Vec<SculptStamp>) {
    stroke_with_radius(heights, x, z, 1.5, raise, accepted)
}

fn stroke_with_radius(
    heights: &[f32],
    x: f32,
    z: f32,
    radius: f32,
    raise: bool,
    accepted: bool,
) -> (MutableClusterGrid, Vec<SculptStamp>) {
    let mesh = SourceMesh::from_heightfield(
        SIDE,
        TERRAIN_NZ + 1,
        heights,
        TERRAIN_WORLD_SIZE,
        TERRAIN_HEIGHT_SCALE,
    )
    .unwrap();
    let mut positions = mesh.positions.clone();
    let mut normals = mesh.normals.clone();
    let before = normals.clone();
    let mut grid = MutableClusterGrid::new(mesh);
    let errors = group_errors(&grid);
    let mut stamps = Vec::new();
    let result = apply_brush_at_world(
        SculptBrush {
            radius,
            strength: 1.,
        },
        x,
        z,
        raise,
        &mut positions,
        &mut normals,
        &mut grid,
        None,
        &mut stamps,
    );
    assert_eq!(result.is_some(), accepted);
    assert!(grid.mesh.positions == positions);
    assert!(grid.mesh.normals == normals);
    if accepted {
        assert_eq!(stamps.len(), 1);
        assert!(!result.unwrap().dirty_chunks.is_empty());
        assert_ne!(errors, group_errors(&grid));
    } else {
        assert!(stamps.is_empty());
        assert!(before == normals);
        assert!(positions.iter().zip(heights).all(|(p, h)| p[1] == *h));
        assert_eq!(errors, group_errors(&grid));
    }
    (grid, stamps)
}

#[test]
fn high_plus_one_low_minus_one_and_mixed_footprints_leave_every_sample_untouched() {
    for y in [100., -30.] {
        for raise in [false, true] {
            stroke(&vec![y; COUNT], 0., 0., raise, false);
            let mut mixed = vec![10.; COUNT];
            // Last affected vertex in row-major order. The rest are writable.
            mixed[CENTER + SIDE + 1] = y;
            stroke(&mixed, 0., 0., raise, false);
        }
    }
}

#[test]
fn crossing_from_inside_saturates_and_an_inward_stroke_can_reenter_the_band() {
    for (y, raise, expected) in [
        (35.75, true, 36.),
        (-7.75, false, -8.),
        (36., true, 36.),
        (-8., false, -8.),
        (36.25, false, 35.25),
        (-8.25, true, -7.25),
        (37., false, 36.),
        (-9., true, -8.),
    ] {
        let mut heights = vec![10.; COUNT];
        heights[CENTER] = y;
        let (grid, stamps) = stroke(&heights, 0., 0., raise, true);
        let delta = if raise { 1. } else { -1. };
        assert_eq!(
            stamps,
            [SculptStamp {
                center: [0., expected, 0.],
                radius: 1.5,
                delta_y: delta
            }]
        );
        assert_eq!(grid.mesh.positions[CENTER][1], expected);
        // At half-radius the quartic brush contributes (1 - 0.5²)².
        assert_eq!(grid.mesh.positions[CENTER + 1][1], 10. + delta * 0.5625);
        assert_eq!(grid.mesh.positions[CENTER + 2][1], 10.);
        let dx = (expected - 10.) / 1.5;
        let length = dx.hypot(1.);
        let n = grid.mesh.normals[CENTER + 1];
        close(n[0], dx / length, 1e-6);
        close(n[1], 1. / length, 1e-6);
        close(n[2], 0., 1e-6);
    }
    for (y, raise) in [
        (37.01, false),
        (-9.01, true),
        (36.001, true),
        (-8.001, false),
    ] {
        let mut heights = vec![10.; COUNT];
        heights[CENTER] = y;
        stroke(&heights, 0., 0., raise, false);
    }
}

#[test]
fn preflight_accounts_for_the_saved_footprint_and_excludes_exact_zero_weight() {
    let mut heights = vec![10.; COUNT];
    heights[CENTER] = 100.;
    let x = 1.499_999_3_f32;
    let z = 0.001_484_84_f32;
    let mut trial = level(heights.clone());
    trial.sculpt_stamps.push(SculptStamp {
        center: [x, 10., z],
        radius: 1.5,
        delta_y: 1.,
    });
    let stored = PlayableLevel::from_text(&trial.to_text().unwrap())
        .unwrap()
        .sculpt_stamps[0];
    assert_eq!(x * x + z * z, 2.25);
    assert!(stored.center[0] * stored.center[0] + stored.center[2] * stored.center[2] < 2.25);
    stroke(&heights, x, z, true, false);

    // Here only the radius changes at persistence. The center already
    // consists of exact six-decimal fields.
    let (x, z, r) = (1.5_f32, 0.001_338_f32, 1.500_000_6_f32);
    trial.sculpt_stamps[0].center = [x, 10., z];
    trial.sculpt_stamps[0].radius = r;
    let stored = PlayableLevel::from_text(&trial.to_text().unwrap())
        .unwrap()
        .sculpt_stamps[0];
    assert_eq!(stored.center, trial.sculpt_stamps[0].center);
    assert_eq!(x * x + z * z, r * r);
    assert!(x * x + z * z < stored.radius * stored.radius);
    stroke_with_radius(&heights, x, z, r, true, false);

    let (grid, stamps) = stroke(&heights, 1.5, 0., true, true);
    assert_eq!(grid.mesh.positions[CENTER][1], 100.);
    assert_eq!(grid.mesh.positions[CENTER + 2][1], 11.);
    trial.sculpt_stamps = stamps;
    let saved = PlayableLevel::from_text(&trial.to_text().unwrap()).unwrap();
    let game = PlayableGame::from_level(Some(&saved), false);
    assert_eq!(game.terrain_height_at(0., 0.), 100.);
    assert_eq!(game.terrain_height_at(1.5, 0.), 11.);
}

fn studio(heights: Vec<f32>) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.apply_playable_level(&level(heights)).unwrap();
    app.camera_zoom = 0.65;
    app.orbit_pitch = 1.15;
    app.orbit_yaw = 0.;
    app.camera_pan_offset = [0., -1., 0.];
    app.set_brush(1.5, 1.);
    app
}

#[test]
fn studio_refuses_both_directions_on_high_and_low_plateaus() {
    for y in [100., -30.] {
        let mut app = studio(vec![y; COUNT]);
        app.camera_pan_offset = [0., y - 11., 0.];
        let incoming = app.export_playable_level("plateau");
        let prior = app.dirty_documents();
        for raise in [true, false] {
            assert!(!app.apply_sculpt_brush(0.5, 0.5, raise));
            assert!(app.mode_status.contains("Height outside"));
            assert!(app.mutable_grid.mesh.positions.iter().all(|p| p[1] == y));
            assert_eq!(app.sculpt_undo_len(), 0);
            assert_eq!(app.sculpt_refit_count, 0);
            assert_eq!(app.export_playable_level("plateau"), incoming);
            assert_eq!(app.dirty_documents(), prior);
        }
    }
}

#[test]
fn rejected_drag_samples_preserve_normals_refit_undo_and_redo_across_a_real_level_save() {
    let mut heights = vec![10.; COUNT];
    heights[CENTER + 4] = 100.;
    let mut app = studio(heights);
    let scratch = Scratch::new();
    app.export_level_to_path(&scratch.0.join("before.bslevel"))
        .unwrap();
    let original = app.mutable_grid.mesh.positions.clone();
    let normals = app.mutable_grid.mesh.normals.clone();
    let original_errors = group_errors(&app.mutable_grid);
    app.begin_sculpt_stroke();
    app.set_brush(5., 1.);
    assert!(!app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(app.mode_status.contains("Height outside"));
    assert_eq!((app.sculpt_refit_count, app.sculpt_undo_len()), (0, 0));
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));

    app.set_brush(1.5, 1.);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    assert!(!app.mode_status.contains("refused"));
    assert_eq!((app.sculpt_refit_count, app.sculpt_undo_len()), (2, 1));
    assert!(app.dirty_documents().contains(&StudioDoc::Terrain));
    let edited = app.mutable_grid.mesh.positions.clone();
    let edited_normals = app.mutable_grid.mesh.normals.clone();
    let edited_errors = group_errors(&app.mutable_grid);
    let stamps = app.sculpt_stamps.clone();
    assert_eq!(stamps.len(), 2);
    assert!(edited[CENTER][1] > 11.5);
    assert_eq!(edited[CENTER + 4][1], 100.);
    assert!(edited_normals != normals);
    let duration = app.last_refit_us;
    app.set_brush(5., 1.);
    assert!(!app.apply_sculpt_brush(0.5, 0.5, false));
    app.end_sculpt_stroke();
    assert_eq!((app.sculpt_refit_count, app.last_refit_us), (2, duration));
    assert_eq!(app.sculpt_stamps, stamps);
    assert!(app.mutable_grid.mesh.positions == edited);
    assert!(app.mutable_grid.mesh.normals == edited_normals);
    assert_eq!(group_errors(&app.mutable_grid), edited_errors);

    assert!(app.undo());
    assert!(app.sculpt_stamps.is_empty());
    assert!(app.mutable_grid.mesh.positions == original);
    assert!(app.mutable_grid.mesh.normals == normals);
    assert_eq!(group_errors(&app.mutable_grid), original_errors);
    assert!(!app.apply_sculpt_brush(0.5, 0.5, true));
    assert_eq!((app.sculpt_undo_len(), app.sculpt_redo_len()), (0, 1));
    assert!(app.redo());
    assert_eq!(app.sculpt_stamps, stamps);
    assert!(app.mutable_grid.mesh.positions == edited);
    assert!(app.mutable_grid.mesh.normals == edited_normals);
    assert_eq!(group_errors(&app.mutable_grid), edited_errors);

    let path = scratch.0.join("mixed.bslevel");
    app.export_level_to_path(&path).unwrap();
    assert!(!app.dirty_documents().contains(&StudioDoc::Terrain));
    drop(app);
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let stored = reopened.load_level_from_path(&path).unwrap();
    let game = PlayableGame::from_level(Some(&stored), false);
    let field = game.terrain_field();
    assert_eq!(field.grid_n() * 2, TERRAIN_NX);
    assert_eq!(stored.sculpt_stamps.len(), 2);
    for (idx, p) in edited.iter().enumerate() {
        let q = reopened.mutable_grid.mesh.positions[idx];
        close(q[1], p[1], 5e-6);
        for (a, b) in reopened.mutable_grid.mesh.normals[idx]
            .iter()
            .zip(edited_normals[idx])
        {
            close(*a, b, 5e-6);
        }
        // The 64-cell runtime shares every second Studio sample. Inspect
        // the raw field so the positive world edges are included too.
        let (row, col) = (idx / SIDE, idx % SIDE);
        if row.is_multiple_of(2) && col.is_multiple_of(2) {
            let sample = field.heights()[(row / 2) * (field.grid_n() + 1) + col / 2];
            close(sample, q[1], 1e-6);
        }
    }
}

#[test]
fn existing_high_and_low_bslevel_stamps_keep_their_legacy_meaning() {
    let mut heights = vec![100.; COUNT];
    for row in heights.as_chunks_mut::<SIDE>().0 {
        row[TERRAIN_NX / 2..].fill(-30.);
    }
    let mut prior = level(heights);
    prior.sculpt_stamps = vec![
        SculptStamp {
            center: [-6., 36., 0.],
            radius: 3.,
            delta_y: 1.,
        },
        SculptStamp {
            center: [6., -8., 0.],
            radius: 3.,
            delta_y: -1.,
        },
    ];
    let dir = Scratch::new();
    let path = dir.0.join("prior.bslevel");
    prior.save_to_path(&path).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_level_from_path(&path).unwrap();
    let copy = dir.0.join("copy.bslevel");
    app.export_level_to_path(&copy).unwrap();
    let saved = PlayableLevel::load_from_path(&copy).unwrap();
    assert_eq!(prior.heightfield, saved.heightfield);
    assert_eq!(prior.sculpt_stamps, saved.sculpt_stamps);
    let game = PlayableGame::from_level(Some(&saved), false);
    for (i, y) in [
        (-12, 100.),
        (-10, 36.),
        (-8, 36.),
        (8, -8.),
        (10, -8.),
        (12, -30.),
    ] {
        let idx = (CENTER as i32 + i) as usize;
        assert_eq!(app.mutable_grid.mesh.positions[idx][1], y);
        assert_eq!(game.terrain_height_at(i as f32 * 0.75, 0.), y);
    }
}

#[test]
fn last_representable_stamp_can_be_saved_and_the_next_is_refused_before_mutation() {
    let mut app = studio(vec![10.; COUNT]);
    app.sculpt_stamps = vec![
        SculptStamp {
            center: [-40., 10., 0.],
            radius: 1.5,
            delta_y: 0.
        };
        MAX_LEVEL_STAMPS - 1
    ];
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let last = app.export_playable_level("full");
    assert_eq!(
        PlayableLevel::from_text(&last.to_text().unwrap())
            .unwrap()
            .sculpt_stamps
            .len(),
        MAX_LEVEL_STAMPS
    );
    let positions = app.mutable_grid.mesh.positions.clone();
    let normals = app.mutable_grid.mesh.normals.clone();
    assert!(!app.apply_sculpt_brush(0.5, 0.5, false));
    assert!(app.mode_status.contains("stamp limit"));
    assert_eq!((app.sculpt_undo_len(), app.sculpt_refit_count), (1, 1));
    assert!(app.mutable_grid.mesh.positions == positions);
    assert!(app.mutable_grid.mesh.normals == normals);
    assert_eq!(app.export_playable_level("full"), last);
    assert!(app.undo_sculpt());
    assert_eq!(app.sculpt_stamps.len(), MAX_LEVEL_STAMPS - 1);
}
