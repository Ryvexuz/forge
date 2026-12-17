use brush_engine::dab::{DabError, RoundDab};
use brush_engine::ppm;
use brush_engine::pressure::{PressureCurve, TiltEllipse};
use brush_engine::replay::{self, PenKind, STROKE_V1_SETTINGS};
use brush_engine::smudge::{self, Stroke};
use brush_engine::stabilizer::{Point, Stabilizer};
use brush_engine::tiles::{
    self, DirtyTiles, TileClip, TileCoord, TileError, TileRect, TiledCanvas,
};

#[test]
fn tiled_multi_dab_stroke_matches_full_canvas_bit_for_bit() {
    let width = 160;
    let height = 73;
    // Start with a non-uniform painted background so source-over compositing is exercised.
    let mut base = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            base[idx] = ((x * 3) % 256) as u8;
            base[idx + 1] = ((y * 5) % 256) as u8;
            base[idx + 2] = (((x + y) * 7) % 256) as u8;
            base[idx + 3] = if (x + y) % 3 == 0 {
                0
            } else {
                ((x * 11 + y) % 255) as u8
            };
        }
    }

    let stroke_dabs: Vec<(RoundDab, [f64; 2], [u8; 3])> = vec![
        (
            RoundDab::new(28.0, 0.85, 0.5, 0.6).unwrap(),
            [12.3, 18.7],
            [220, 40, 20],
        ),
        (
            RoundDab::new(36.0, 1.0, 0.25, 0.45).unwrap(),
            [31.5, 31.5],
            [40, 180, 90],
        ),
        (
            RoundDab::new(22.0, 0.7, 1.0, 0.8).unwrap(),
            [64.0, 32.0],
            [20, 80, 240],
        ),
        (
            RoundDab::new(45.0, 0.9, 0.0, 0.35).unwrap(),
            [95.8, 63.2],
            [250, 200, 10],
        ),
        (
            RoundDab::new(30.0, 0.6, 0.75, 0.9).unwrap(),
            [158.0, 71.5],
            [130, 30, 190],
        ),
        (
            RoundDab::new(18.0, 1.0, 0.4, 0.5).unwrap(),
            [-2.5, 36.0],
            [255, 255, 255],
        ),
    ];

    let mut full = base.clone();
    for (dab, center, color) in &stroke_dabs {
        dab.stamp(&mut full, width, height, *center, *color)
            .unwrap();
    }

    for tile_size in [17, 32, 64] {
        // 1. TiledCanvas path
        let mut tiled = TiledCanvas::from_rgba(&base, width, height, tile_size).unwrap();
        for (dab, center, color) in &stroke_dabs {
            tiled.stamp_dab(dab, *center, *color).unwrap();
        }
        assert_eq!(
            tiled.to_rgba(),
            full,
            "TiledCanvas (tile_size={tile_size}) must match full-canvas RoundDab::stamp bit-for-bit"
        );

        // 2. Per-tile ROI clip path on flat buffer
        let mut clipped = base.clone();
        let clips = tiles::iter_tile_clips(width, height, tile_size).unwrap();
        for (dab, center, color) in &stroke_dabs {
            for clip in &clips {
                tiles::stamp_dab_clipped(
                    dab,
                    &mut clipped,
                    width,
                    height,
                    *center,
                    *color,
                    clip.rect,
                )
                .unwrap();
            }
        }
        assert_eq!(
            clipped, full,
            "per-tile stamp_dab_clipped (tile_size={tile_size}) must match full-canvas bit-for-bit"
        );

        // 3. Standalone per-tile buffer assembly path
        let mut tile_buffers: Vec<(TileClip, Vec<u8>)> = clips
            .iter()
            .map(|&clip| {
                let mut buf = vec![0u8; clip.rect.width * clip.rect.height * 4];
                for row in 0..clip.rect.height {
                    let src = ((clip.rect.y + row) * width + clip.rect.x) * 4;
                    let dst = row * clip.rect.width * 4;
                    buf[dst..dst + clip.rect.width * 4]
                        .copy_from_slice(&base[src..src + clip.rect.width * 4]);
                }
                (clip, buf)
            })
            .collect();
        for (dab, center, color) in &stroke_dabs {
            for (clip, buf) in &mut tile_buffers {
                tiles::stamp_dab_into_tile(dab, buf, clip.rect, *center, *color).unwrap();
            }
        }
        let mut assembled = vec![0u8; width * height * 4];
        for (clip, buf) in &tile_buffers {
            for row in 0..clip.rect.height {
                let src = row * clip.rect.width * 4;
                let dst = ((clip.rect.y + row) * width + clip.rect.x) * 4;
                assembled[dst..dst + clip.rect.width * 4]
                    .copy_from_slice(&buf[src..src + clip.rect.width * 4]);
            }
        }
        assert_eq!(
            assembled, full,
            "standalone stamp_dab_into_tile (tile_size={tile_size}) must match full-canvas bit-for-bit"
        );
    }
}

#[test]
fn stroke_v1_replay_on_tiled_canvas_matches_golden_bit_for_bit() {
    let log = include_str!("fixtures/stroke_v1.csv");
    let events = replay::parse_pen_events(log).unwrap();
    let reference = replay::replay(&events, &STROKE_V1_SETTINGS).unwrap();

    let mut tiled =
        TiledCanvas::new(STROKE_V1_SETTINGS.width, STROKE_V1_SETTINGS.height, 32).unwrap();
    let mut stabilizer = Stabilizer::new();
    let mut last_pressure = None;
    for event in &events {
        let (point, pressure) = match event.kind {
            PenKind::Down | PenKind::Move => {
                let p = stabilizer
                    .push(Point {
                        x: event.x,
                        y: event.y,
                    })
                    .unwrap();
                last_pressure = Some(event.pressure());
                (Some(p), event.pressure())
            }
            PenKind::Up => {
                let p = stabilizer.pen_up();
                let prev = last_pressure.take().unwrap();
                (p, prev)
            }
        };
        if let Some(pt) = point {
            let response = PressureCurve.sample(pressure).unwrap();
            let dab = RoundDab::new(
                f64::from(response.size),
                1.0,
                STROKE_V1_SETTINGS.hardness,
                f64::from(response.opacity),
            )
            .unwrap();
            tiled
                .stamp_dab(&dab, [pt.x, pt.y], STROKE_V1_SETTINGS.color)
                .unwrap();
        }
    }

    assert_eq!(tiled.to_rgba(), reference.pixels);
    let mut flattened_ppm = Vec::new();
    let tiled_replay = replay::Replay {
        pixels: tiled.to_rgba(),
        width: reference.width,
        height: reference.height,
        frames: reference.frames,
    };
    ppm::write(
        &mut flattened_ppm,
        &replay::flatten_over_white(&tiled_replay),
    )
    .unwrap();
    assert_eq!(
        flattened_ppm.as_slice(),
        include_bytes!("golden/stroke_v1.ppm").as_slice()
    );
}

#[test]
fn tilted_dab_tile_clipped_matches_full_canvas_and_respects_orientation() {
    let width = 128;
    let height = 96;
    let dab = RoundDab::new(40.0, 1.0, 0.5, 0.7).unwrap();

    // Zero tilt must match RoundDab::stamp bit-for-bit.
    let zero_tilt = TiltEllipse::from_degrees(0.0, 0.0, 45.0).unwrap();
    let mut round_buf = vec![0u8; width * height * 4];
    dab.stamp(&mut round_buf, width, height, [63.5, 47.5], [100, 150, 200])
        .unwrap();
    let mut zero_tilted_buf = vec![0u8; width * height * 4];
    tiles::stamp_tilted(
        &dab,
        &zero_tilt,
        &mut zero_tilted_buf,
        width,
        height,
        [63.5, 47.5],
        [100, 150, 200],
    )
    .unwrap();
    assert_eq!(zero_tilted_buf, round_buf);

    // Multi-dab tilted stroke across tile boundaries.
    let tilts = [
        (
            TiltEllipse::from_degrees(60.0, 0.0, 0.0).unwrap(),
            [32.0, 32.0],
            [220, 50, 30],
        ),
        (
            TiltEllipse::from_degrees(0.0, 60.0, 0.0).unwrap(),
            [64.0, 48.0],
            [30, 190, 80],
        ),
        (
            TiltEllipse::from_degrees(45.0, 30.0, 25.0).unwrap(),
            [95.5, 63.5],
            [50, 80, 240],
        ),
    ];

    let mut full = vec![0u8; width * height * 4];
    let mut tiled = TiledCanvas::new(width, height, 32).unwrap();
    let mut clipped = vec![0u8; width * height * 4];
    let clips = tiles::iter_tile_clips(width, height, 32).unwrap();

    for (tilt, center, color) in &tilts {
        tiles::stamp_tilted(&dab, tilt, &mut full, width, height, *center, *color).unwrap();
        tiled.stamp_tilted_dab(&dab, tilt, *center, *color).unwrap();
        for clip in &clips {
            tiles::stamp_tilted_dab_clipped(
                &dab,
                tilt,
                &mut clipped,
                width,
                height,
                *center,
                *color,
                clip.rect,
            )
            .unwrap();
        }
    }
    assert_eq!(tiled.to_rgba(), full);
    assert_eq!(clipped, full);

    // Verify orientation: horizontal tilt elongates along X; vertical tilt along Y.
    let horiz = TiltEllipse::from_degrees(60.0, 0.0, 0.0).unwrap();
    let vert = TiltEllipse::from_degrees(0.0, 60.0, 0.0).unwrap();
    let mut h_canvas = TiledCanvas::new(64, 64, 32).unwrap();
    let mut v_canvas = TiledCanvas::new(64, 64, 32).unwrap();
    h_canvas
        .stamp_tilted_dab(&dab, &horiz, [32.0, 32.0], [255, 255, 255])
        .unwrap();
    v_canvas
        .stamp_tilted_dab(&dab, &vert, [32.0, 32.0], [255, 255, 255])
        .unwrap();
    // Point at (+15, 0) from center: inside horizontal major axis (r=20), outside vertical minor axis (r=10).
    assert!(h_canvas.pixel(47, 32).unwrap()[3] > 0);
    assert_eq!(v_canvas.pixel(47, 32).unwrap()[3], 0);
    // Point at (0, +15) from center: outside horizontal minor axis, inside vertical major axis.
    assert_eq!(h_canvas.pixel(32, 47).unwrap()[3], 0);
    assert!(v_canvas.pixel(32, 47).unwrap()[3] > 0);
}

#[test]
fn tiled_smudge_matches_full_canvas_bit_for_bit_including_boundaries_and_saturation() {
    let width = 97;
    let height = 53;
    let mut initial = vec![0u8; width * height * 4];
    RoundDab::new(24.0, 1.0, 0.7, 1.0)
        .unwrap()
        .stamp(&mut initial, width, height, [28.0, 26.0], [231, 117, 53])
        .unwrap();
    RoundDab::new(20.0, 1.0, 0.5, 0.9)
        .unwrap()
        .stamp(&mut initial, width, height, [52.0, 28.0], [42, 180, 220])
        .unwrap();

    let dab = RoundDab::new(12.0, 1.0, 0.5, 0.75).unwrap();
    let centers: Vec<[usize; 2]> = (24..80)
        .step_by(2)
        .map(|x| [x, 26 + ((x / 4) % 5)])
        .chain((18..76).rev().step_by(3).map(|x| [x, 29]))
        .collect();

    let mut full = initial.clone();
    let full_left = smudge::smudge_stroke(&dab, &mut full, width, height, &centers).unwrap();

    for tile_size in [16, 32] {
        let mut tiled = TiledCanvas::from_rgba(&initial, width, height, tile_size).unwrap();
        let tiled_left = tiled.smudge_stroke(&dab, &centers).unwrap();
        assert_eq!(tiled_left, full_left);
        assert_eq!(
            tiled.to_rgba(),
            full,
            "tiled smudge (tile_size={tile_size}) must match full-canvas smudge bit-for-bit"
        );
        assert!(!tiled.dirty_tiles().is_empty());
    }

    // Step-by-step Stroke vs TiledSmudgeStroke parity at every dab.
    let mut full_step = initial.clone();
    let mut tiled_step = TiledCanvas::from_rgba(&initial, width, height, 32).unwrap();
    let mut s_full = Stroke::begin(&dab, &mut full_step, width, height, centers[0]).unwrap();
    let mut s_tiled = tiled_step.begin_smudge(&dab, centers[0]).unwrap();
    assert_eq!(s_tiled.held(), s_full.held());
    assert_eq!(tiled_step.to_rgba(), full_step);
    for &c in &centers[1..] {
        s_full.dab(&dab, &mut full_step, width, height, c).unwrap();
        tiled_step.smudge_dab(&mut s_tiled, &dab, c).unwrap();
        assert_eq!(s_tiled.held(), s_full.held());
        assert_eq!(tiled_step.to_rgba(), full_step);
    }
    let left_full = s_full.finish(&dab, &mut full_step, width, height).unwrap();
    let left_tiled = tiled_step.finish_smudge(s_tiled, &dab).unwrap();
    assert_eq!(left_tiled, left_full);
    assert_eq!(tiled_step.to_rgba(), full_step);

    // Saturated overflow case: finish must spill across tiles in identical row-major order.
    let sat_w = 40;
    let sat_h = 20;
    let sat_dab = RoundDab::new(6.0, 1.0, 1.0, 1.0).unwrap();
    let mut sat_full = vec![255u8; sat_w * sat_h * 4];
    let mut sat_tiled = TiledCanvas::from_rgba(&sat_full, sat_w, sat_h, 16).unwrap();
    let sat_centers = [[4, 4], [34, 15]];
    let sat_full_left =
        smudge::smudge_stroke(&sat_dab, &mut sat_full, sat_w, sat_h, &sat_centers).unwrap();
    let sat_tiled_left = sat_tiled.smudge_stroke(&sat_dab, &sat_centers).unwrap();
    assert_eq!(sat_full_left, [0; 4]);
    assert_eq!(sat_tiled_left, [0; 4]);
    assert_eq!(sat_tiled.to_rgba(), sat_full);

    // Full-canvas clip smudge matches full-canvas smudge bit-for-bit.
    let mut clipped_full = initial.clone();
    let clipped_left = tiles::smudge_stroke_clipped(
        &dab,
        &mut clipped_full,
        width,
        height,
        &centers,
        TileRect::new(0, 0, width, height),
    )
    .unwrap();
    assert_eq!(clipped_left, full_left);
    assert_eq!(clipped_full, full);

    // Sub-rect clip smudge must not touch pixels outside the clip and must conserve mass inside.
    let sub_clip = TileRect::new(20, 16, 40, 24);
    let mut clipped_sub = initial.clone();
    let sub_left =
        tiles::smudge_stroke_clipped(&dab, &mut clipped_sub, width, height, &centers, sub_clip)
            .unwrap();
    let mut sum_before = [0i64; 4];
    let mut sum_after = [0i64; 4];
    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            if sub_clip.contains(x, y) {
                for c in 0..4 {
                    sum_before[c] += i64::from(initial[idx + c]);
                    sum_after[c] += i64::from(clipped_sub[idx + c]);
                }
            } else {
                assert_eq!(
                    &clipped_sub[idx..idx + 4],
                    &initial[idx..idx + 4],
                    "pixel ({x}, {y}) outside clip must not be modified"
                );
            }
        }
    }
    for c in 0..4 {
        assert_eq!(sum_after[c] + sub_left[c], sum_before[c]);
    }
}

#[test]
fn dirty_tiles_exact_set_and_bounding_box() {
    // Canvas 160x160 with tile_size 64 -> 3x3 tiles (right/bottom edge tiles are 32px wide/tall).
    let mut canvas = TiledCanvas::new(160, 160, 64).unwrap();
    assert_eq!(canvas.grid_width(), 3);
    assert_eq!(canvas.grid_height(), 3);
    assert_eq!(canvas.allocated_tile_count(), 0);
    assert!(canvas.dirty_tiles().is_empty());

    // Dab centered at (60, 60) with diameter 8 (radius 4): covered pixels are 57..=63.
    // Pixel 64 has distance 4.0 == radius (excluded!), so tile (1, 0), (0, 1), (1, 1) must NOT be dirty!
    let dab = RoundDab::new(8.0, 1.0, 1.0, 1.0).unwrap();
    let touched = canvas
        .stamp_dab(&dab, [60.0, 60.0], [200, 100, 50])
        .unwrap();
    assert_eq!(touched, vec![TileCoord::new(0, 0)]);
    assert_eq!(canvas.allocated_tile_count(), 1);
    assert_eq!(canvas.dirty_tiles().coords(), vec![TileCoord::new(0, 0)]);
    assert_eq!(
        canvas.dirty_tiles().bounding_tile_coords(),
        Some((TileCoord::new(0, 0), TileCoord::new(0, 0)))
    );
    assert_eq!(
        canvas.dirty_tiles().bounding_pixel_rect(),
        Some(TileRect::new(0, 0, 64, 64))
    );

    // Same geometric check via standalone DirtyTiles tracker.
    let mut tracker = DirtyTiles::new(160, 160, 64).unwrap();
    assert_eq!(tracker.mark_dab(&dab, [60.0, 60.0]).unwrap(), 1);
    assert_eq!(tracker.coords(), vec![TileCoord::new(0, 0)]);

    // Drain dirty tiles and stamp across the 4-way corner at (64, 64).
    let drained = canvas.take_dirty_tiles();
    assert_eq!(drained, vec![TileCoord::new(0, 0)]);
    assert!(canvas.dirty_tiles().is_empty());

    let corner_touched = canvas.stamp_dab(&dab, [64.0, 64.0], [10, 200, 30]).unwrap();
    assert_eq!(
        corner_touched,
        vec![
            TileCoord::new(0, 0),
            TileCoord::new(1, 0),
            TileCoord::new(0, 1),
            TileCoord::new(1, 1),
        ]
    );
    assert_eq!(canvas.allocated_tile_count(), 4);
    assert_eq!(
        canvas.dirty_tiles().bounding_tile_coords(),
        Some((TileCoord::new(0, 0), TileCoord::new(1, 1)))
    );
    assert_eq!(
        canvas.dirty_tiles().bounding_pixel_rect(),
        Some(TileRect::new(0, 0, 128, 128))
    );

    // Stamp in the partial bottom-right tile (2, 2) covering [128..160, 128..160].
    let edge_touched = canvas
        .stamp_dab(&dab, [150.0, 150.0], [50, 50, 250])
        .unwrap();
    assert_eq!(edge_touched, vec![TileCoord::new(2, 2)]);
    assert_eq!(canvas.allocated_tile_count(), 5);
    assert_eq!(
        canvas.dirty_tiles().bounding_pixel_rect(),
        Some(TileRect::new(0, 0, 160, 160))
    );
    let clips = canvas.dirty_tiles().tile_clips();
    assert_eq!(
        clips.last().copied(),
        Some(TileClip {
            coord: TileCoord::new(2, 2),
            rect: TileRect::new(128, 128, 32, 32),
        })
    );

    // Merge trackers and check mismatch error.
    let mut other = DirtyTiles::new(160, 160, 64).unwrap();
    other.mark_pixel(159, 0).unwrap();
    tracker.extend_from(&other).unwrap();
    assert!(tracker.contains(TileCoord::new(2, 0)));
    let wrong_size = DirtyTiles::new(160, 160, 32).unwrap();
    assert_eq!(
        tracker.extend_from(&wrong_size),
        Err(TileError::CanvasMismatch)
    );
}

#[test]
fn validation_errors_are_atomic_and_extreme_inputs_match_round_dab() {
    assert_eq!(
        TiledCanvas::new(64, 64, 0).unwrap_err(),
        TileError::InvalidTileSize
    );
    assert_eq!(
        TiledCanvas::new(0, 64, 16).unwrap_err(),
        TileError::InvalidCanvas
    );
    assert_eq!(
        TiledCanvas::new(usize::MAX, 2, 16).unwrap_err(),
        TileError::InvalidCanvas
    );

    let mut canvas = TiledCanvas::new(32, 32, 16).unwrap();
    let dab = RoundDab::new(8.0, 1.0, 1.0, 1.0).unwrap();
    canvas
        .stamp_dab(&dab, [10.0, 10.0], [200, 100, 50])
        .unwrap();
    canvas.clear_dirty_tiles();
    let snapshot = canvas.to_rgba();

    assert_eq!(
        canvas.stamp_dab(&dab, [f64::NAN, 10.0], [255; 3]),
        Err(TileError::Dab(DabError::InvalidCenter))
    );
    let bad_tilt = TiltEllipse {
        major_axis: 0.0,
        minor_axis: 0.5,
        angle_degrees: 0.0,
    };
    assert_eq!(
        canvas.stamp_tilted_dab(&dab, &bad_tilt, [10.0, 10.0], [255; 3]),
        Err(TileError::InvalidTilt)
    );
    assert_eq!(
        canvas.smudge_stroke(&dab, &[[10, 10], [32, 10]]),
        Err(TileError::Dab(DabError::InvalidCenter))
    );
    assert_eq!(
        canvas.smudge_stroke(&dab, &[]),
        Err(TileError::Dab(DabError::InvalidCenter))
    );
    assert_eq!(canvas.to_rgba(), snapshot);
    assert!(canvas.dirty_tiles().is_empty());

    // Extreme finite inputs match RoundDab::stamp bit-for-bit.
    for diameter in [f64::from_bits(1), f64::MIN_POSITIVE, f64::MAX] {
        let extreme = RoundDab::new(diameter, 1.0, 1.0, 1.0).unwrap();
        let mut full = vec![0u8; 4 * 4 * 4];
        let mut tiled = TiledCanvas::new(4, 4, 2).unwrap();
        extreme
            .stamp(&mut full, 4, 4, [0.0, 0.0], [255; 3])
            .unwrap();
        tiled.stamp_dab(&extreme, [0.0, 0.0], [255; 3]).unwrap();
        assert_eq!(tiled.to_rgba(), full);

        extreme
            .stamp(&mut full, 4, 4, [-f64::MAX, -f64::MAX], [255; 3])
            .unwrap();
        tiled
            .stamp_dab(&extreme, [-f64::MAX, -f64::MAX], [255; 3])
            .unwrap();
        assert_eq!(tiled.to_rgba(), full);
    }
}
