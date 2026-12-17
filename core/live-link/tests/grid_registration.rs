use live_link::level::{GridRegistration, LevelError, PlayableLevel, TerrainHeightfield};

const FOUR_BY_THREE_CORNER_ASC: &str = "\
ncols 4
nrows 3
xllcorner 100
yllcorner 200
cellsize 25
NODATA_value -9999
100 110 120 130
140 150 160 170
180 190 200 210
";

const FOUR_BY_THREE_CENTER_ASC: &str = "\
ncols 4
nrows 3
xllcenter 112.5
yllcenter 212.5
cellsize 25
NODATA_value -9999
100 110 120 130
140 150 160 170
180 190 200 210
";

fn assert_pair_close(actual: [f64; 2], expected: [f64; 2], tol: f64, label: &str) {
    assert!(
        (actual[0] - expected[0]).abs() <= tol && (actual[1] - expected[1]).abs() <= tol,
        "{label}: expected {expected:?} (+/- {tol}), got {actual:?}"
    );
}

#[test]
fn four_by_three_grid_maps_landmarks_inverts_roundtrips_and_matches_legacy() {
    let (level, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "landmark_grid",
        FOUR_BY_THREE_CORNER_ASC,
        96.0,
        11.0,
    )
    .expect("import 4x3 corner DEM with registration");

    assert_eq!(reg.source_ncols(), 4);
    assert_eq!(reg.source_nrows(), 3);
    assert_eq!(reg.xll_center(), 112.5);
    assert_eq!(reg.yll_center(), 212.5);
    assert_eq!(reg.cell_size(), 25.0);
    assert_eq!(reg.world_size(), 96.0);
    assert_eq!(reg.source_center_bounds(), ([112.5, 212.5], [187.5, 262.5]));

    // Forward landmarks from GAP6-05 specification.
    let nw = reg
        .locate_source_on_level(&level, [112.5, 262.5])
        .expect("NW sample center");
    assert_pair_close(nw.level_xz, [-48.0, -48.0], 1e-12, "NW forward");
    assert!((nw.height - 0.0).abs() < 1e-5, "NW height={}", nw.height);

    let se = reg
        .locate_source_on_level(&level, [187.5, 212.5])
        .expect("SE sample center");
    assert_pair_close(se.level_xz, [48.0, 48.0], 1e-12, "SE forward");
    assert!((se.height - 11.0).abs() < 1e-5, "SE height={}", se.height);

    let mid = reg
        .locate_source_on_level(&level, [137.5, 237.5])
        .expect("interior sample center");
    assert_pair_close(mid.level_xz, [-16.0, 0.0], 1e-12, "interior forward");
    assert!(
        (mid.height - 5.0).abs() < 1e-5,
        "interior height={}",
        mid.height
    );
    assert_eq!(mid.position_f32(), [-16.0, mid.height, 0.0]);

    // Inverse coordinate round-trips.
    assert_pair_close(
        reg.level_xz_to_source([-48.0, -48.0]).unwrap(),
        [112.5, 262.5],
        1e-12,
        "NW inverse",
    );
    assert_pair_close(
        reg.level_xz_to_source([48.0, 48.0]).unwrap(),
        [187.5, 212.5],
        1e-12,
        "SE inverse",
    );
    assert_pair_close(
        reg.level_xz_to_source([-16.0, 0.0]).unwrap(),
        [137.5, 237.5],
        1e-12,
        "interior inverse",
    );

    // Every cell center maps cleanly, inverts back to itself, and samples its exact height.
    for row in 0..3 {
        for col in 0..4 {
            let src_xy = reg.cell_center_source_xy(col, row).unwrap();
            let lvl_xz = reg.source_to_level_xz(src_xy).unwrap();
            let recovered = reg.level_xz_to_source(lvl_xz).unwrap();
            assert_pair_close(recovered, src_xy, 1e-12, "cell center inverse");

            let expected_h = (row * 4 + col) as f32;
            let h_from_src = reg.sample_level_height_at_source(&level, src_xy).unwrap();
            let h_from_lvl = reg.sample_level_height_at_level_xz(&level, lvl_xz).unwrap();
            assert!((h_from_src - expected_h).abs() < 1e-5);
            assert!((h_from_lvl - expected_h).abs() < 1e-5);
        }
    }

    // Sub-cell midpoint (col=1.5, row=1.5) -> average of heights 5, 6, 9, 10 = 7.5.
    let sub_src = [150.0, 225.0];
    let sub_lvl = reg.source_to_level_xz(sub_src).unwrap();
    assert_pair_close(sub_lvl, [0.0, 24.0], 1e-12, "sub-cell forward");
    assert_pair_close(
        reg.level_xz_to_source(sub_lvl).unwrap(),
        sub_src,
        1e-12,
        "sub-cell inverse",
    );
    assert!((reg.sample_level_height_at_source(&level, sub_src).unwrap() - 7.5).abs() < 1e-5);

    // Equivalent xllcenter/yllcenter headers yield the exact same registration and level.
    let (center_level, center_reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "landmark_grid",
        FOUR_BY_THREE_CENTER_ASC,
        96.0,
        11.0,
    )
    .expect("import 4x3 center DEM with registration");
    assert_eq!(center_reg, reg);
    assert_eq!(center_level, level);

    // BSLEVEL 1 serialization matches the legacy importer byte-for-byte.
    let legacy =
        PlayableLevel::from_esri_ascii_dem("landmark_grid", FOUR_BY_THREE_CORNER_ASC, 96.0, 11.0)
            .expect("legacy importer");
    let encoded = level.to_text().expect("serialize registered level");
    let legacy_encoded = legacy.to_text().expect("serialize legacy level");
    assert_eq!(encoded, legacy_encoded);
    assert_eq!(center_level.to_text().unwrap(), legacy_encoded);

    // Serialize, save to disk, reopen the real level, and resample with the retained registration.
    let scratch = foundation::native::resolve_scratch_dir(None);
    std::fs::create_dir_all(&scratch).unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let level_path = scratch.join(format!("grid-reg-{}-{nonce}.bslevel", std::process::id()));
    level
        .save_to_path(&level_path)
        .expect("save BSLEVEL 1 file");
    let reopened = PlayableLevel::load_from_path(&level_path).expect("reopen BSLEVEL 1 file");
    std::fs::remove_file(&level_path).unwrap();

    assert_eq!(reopened.to_text().unwrap(), encoded);
    let reopened_nw = reg
        .locate_source_on_level(&reopened, [112.5, 262.5])
        .unwrap();
    let reopened_se = reg
        .locate_source_on_level(&reopened, [187.5, 212.5])
        .unwrap();
    let reopened_mid = reg
        .locate_source_on_level(&reopened, [137.5, 237.5])
        .unwrap();
    assert_pair_close(reopened_nw.level_xz, [-48.0, -48.0], 1e-12, "reopened NW");
    assert_pair_close(reopened_se.level_xz, [48.0, 48.0], 1e-12, "reopened SE");
    assert_pair_close(reopened_mid.level_xz, [-16.0, 0.0], 1e-12, "reopened mid");
    assert!((reopened_nw.height - 0.0).abs() < 1e-5);
    assert!((reopened_se.height - 11.0).abs() < 1e-5);
    assert!((reopened_mid.height - 5.0).abs() < 1e-5);
    assert!(
        (reg.sample_level_height_at_source(&reopened, sub_src)
            .unwrap()
            - 7.5)
            .abs()
            < 1e-5
    );
}

#[test]
fn one_hundred_thirty_column_ramp_uses_original_source_span_not_reduced_width() {
    let ncols = 130usize;
    let nrows = 3usize;
    let xllcorner = 1000.0;
    let yllcorner = 2000.0;
    let cellsize = 10.0;
    let world_size = 96.0_f32;
    let height_scale = 129.0_f32;

    let mut asc = format!(
        "ncols {ncols}\nnrows {nrows}\nxllcorner {xllcorner}\nyllcorner {yllcorner}\ncellsize {cellsize}\nNODATA_value -9999\n"
    );
    let row_line = (0..ncols)
        .map(|c| format!("{c}"))
        .collect::<Vec<_>>()
        .join(" ");
    for _ in 0..nrows {
        asc.push_str(&row_line);
        asc.push('\n');
    }

    let (level, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "ramp_130",
        &asc,
        world_size,
        height_scale,
    )
    .expect("import 130-column ramp");

    // Heightfield is reduced to 129 columns while registration retains 130 source columns.
    let hf = level.heightfield.as_ref().expect("heightfield present");
    assert_eq!(hf.ncols, 129);
    assert_eq!(hf.nrows, 3);
    assert_eq!(reg.source_ncols(), 130);
    assert_eq!(reg.source_nrows(), 3);

    // Byte-for-byte parity with legacy importer.
    let legacy = PlayableLevel::from_esri_ascii_dem("ramp_130", &asc, world_size, height_scale)
        .expect("legacy 130-column import");
    assert_eq!(level.to_text().unwrap(), legacy.to_text().unwrap());

    // Easternmost sample center is col 129 -> x = 1005 + 129 * 10 = 2295.
    // A buggy implementation using the reduced width (129 -> span 128 * 10 = 1280)
    // would reject x = 2295 as out-of-range and misplace interior columns.
    let west = reg
        .locate_source_on_level(&level, [1005.0, 2025.0])
        .expect("col 0 west edge");
    assert_pair_close(west.level_xz, [-48.0, -48.0], 1e-12, "ramp west");
    assert!((west.height - 0.0).abs() < 1e-4);

    let east = reg
        .locate_source_on_level(&level, [2295.0, 2005.0])
        .expect("col 129 east edge");
    assert_pair_close(east.level_xz, [48.0, 48.0], 1e-12, "ramp east");
    assert!((east.height - 129.0).abs() < 1e-4);

    // Column 64: x = 1005 + 64 * 10 = 1645.
    // True level_x = -48 + (64 / 129) * 96 ≈ -0.372093, height = 64.0.
    // (Reduced-width bug would give level_x = 0.0 and height = 64.5.)
    let col64_src = [1645.0, 2015.0];
    let col64 = reg
        .locate_source_on_level(&level, col64_src)
        .expect("col 64 interior");
    let expected_x = -48.0 + (64.0 / 129.0) * 96.0;
    assert_pair_close(col64.level_xz, [expected_x, 0.0], 1e-11, "ramp col 64");
    assert!(
        (col64.height - 64.0).abs() < 1e-3,
        "expected height 64.0, got {}",
        col64.height
    );
    assert_pair_close(
        reg.level_xz_to_source(col64.level_xz).unwrap(),
        col64_src,
        1e-10,
        "ramp col 64 inverse",
    );

    // Serialize/reopen round-trip preserves resampling accuracy on the 130-column ramp.
    let reopened = PlayableLevel::from_text(&level.to_text().unwrap()).unwrap();
    let reopened_col64 = reg.locate_source_on_level(&reopened, col64_src).unwrap();
    let reopened_east = reg
        .locate_source_on_level(&reopened, [2295.0, 2005.0])
        .unwrap();
    assert!((reopened_col64.height - 64.0).abs() < 1e-3);
    assert!((reopened_east.height - 129.0).abs() < 1e-3);
}

#[test]
fn one_hundred_thirty_row_north_south_ramp_uses_original_source_rows() {
    let ncols = 3usize;
    let nrows = 130usize;
    let mut asc =
        format!("ncols {ncols}\nnrows {nrows}\nxllcenter 50.0\nyllcenter 100.0\ncellsize 5.0\n");
    for r in 0..nrows {
        asc.push_str(&format!("{r} {r} {r}\n"));
    }
    let (level, reg) =
        PlayableLevel::from_esri_ascii_dem_with_registration("ns_ramp_130", &asc, 64.0, 129.0)
            .expect("import 130-row ramp");
    assert_eq!(level.heightfield.as_ref().unwrap().nrows, 129);
    assert_eq!(reg.source_nrows(), 130);

    // Northmost row 0 -> y = 100 + 129 * 5 = 745 -> z = -32, height = 0.
    let north = reg.locate_source_on_level(&level, [55.0, 745.0]).unwrap();
    assert_pair_close(north.level_xz, [0.0, -32.0], 1e-12, "north edge");
    assert!((north.height - 0.0).abs() < 1e-4);

    // Southmost row 129 -> y = 100 -> z = +32, height = 129.
    let south = reg.locate_source_on_level(&level, [55.0, 100.0]).unwrap();
    assert_pair_close(south.level_xz, [0.0, 32.0], 1e-12, "south edge");
    assert!((south.height - 129.0).abs() < 1e-4);
}

#[test]
fn nodata_cells_preserve_legacy_normalization_and_bslevel_bytes() {
    let dem = "\
ncols 4
nrows 3
xllcorner 100
yllcorner 200
cellsize 25
NODATA_value -9999
100 110 120 130
140 -9999 160 170
180 190 200 210
";
    let legacy = PlayableLevel::from_esri_ascii_dem("nodata_dem", dem, 96.0, 11.0).unwrap();
    let (registered, reg) =
        PlayableLevel::from_esri_ascii_dem_with_registration("nodata_dem", dem, 96.0, 11.0)
            .unwrap();
    assert_eq!(registered.to_text().unwrap(), legacy.to_text().unwrap());
    let sample = reg
        .sample_level_height_at_source(&registered, [137.5, 237.5])
        .unwrap();
    assert!(sample.is_finite());
}

#[test]
fn rejects_mixed_origins_ragged_rows_bad_spacing_nonfinite_and_outside_points() {
    // 1. Mixed origin headers: xllcorner + yllcenter, xllcenter + yllcorner, both corner & center, missing origin.
    let mixed_corner_center = "\
ncols 4
nrows 3
xllcorner 100
yllcenter 212.5
cellsize 25
100 110 120 130
140 150 160 170
180 190 200 210
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "bad",
            mixed_corner_center,
            96.0,
            11.0
        ),
        Err(LevelError::Malformed(_))
    ));

    let mixed_center_corner = "\
ncols 4
nrows 3
xllcenter 112.5
yllcorner 200
cellsize 25
100 110 120 130
140 150 160 170
180 190 200 210
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "bad",
            mixed_center_corner,
            96.0,
            11.0
        ),
        Err(LevelError::Malformed(_))
    ));

    let missing_yll = "\
ncols 4
nrows 3
xllcorner 100
cellsize 25
100 110 120 130
140 150 160 170
180 190 200 210
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", missing_yll, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));

    let both_x_origins = "\
ncols 4
nrows 3
xllcorner 100
xllcenter 112.5
yllcorner 200
cellsize 25
100 110 120 130
140 150 160 170
180 190 200 210
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", both_x_origins, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));

    // 2. Ragged grid with the exact right total cell count (3 + 5 + 4 = 12 == 4 * 3).
    let ragged_right_total = "\
ncols 4
nrows 3
xllcorner 100
yllcorner 200
cellsize 25
100 110 120
130 140 150 160 170
180 190 200 210
";
    // Legacy parser remains unchanged and accepts flat token count.
    assert!(
        PlayableLevel::from_esri_ascii_dem("legacy_ok", ragged_right_total, 96.0, 11.0).is_ok()
    );
    // Opt-in registration path rejects the ragged row widths.
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", ragged_right_total, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));

    // Also reject 6 + 6 = 12 cells across 2 rows for a 4x3 declaration.
    let two_rows_right_total = "\
ncols 4
nrows 3
xllcorner 100
yllcorner 200
cellsize 25
100 110 120 130 140 150
160 170 180 190 200 210
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "bad",
            two_rows_right_total,
            96.0,
            11.0
        ),
        Err(LevelError::Malformed(_))
    ));

    // 3. Zero and negative spacing.
    let zero_spacing = FOUR_BY_THREE_CORNER_ASC.replace("cellsize 25", "cellsize 0");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", &zero_spacing, 96.0, 11.0),
        Err(LevelError::OutOfRange(_))
    ));

    let neg_spacing = FOUR_BY_THREE_CORNER_ASC.replace("cellsize 25", "cellsize -25");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", &neg_spacing, 96.0, 11.0),
        Err(LevelError::OutOfRange(_))
    ));

    // 4. Non-finite header coordinates and spacing.
    let nan_origin = FOUR_BY_THREE_CORNER_ASC.replace("xllcorner 100", "xllcorner NaN");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", &nan_origin, 96.0, 11.0),
        Err(LevelError::NonFinite(_))
    ));
    let inf_spacing = FOUR_BY_THREE_CORNER_ASC.replace("cellsize 25", "cellsize inf");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", &inf_spacing, 96.0, 11.0),
        Err(LevelError::NonFinite(_))
    ));

    // Duplicate header & interleaved header after data.
    let dup_cellsize = format!("cellsize 25\n{FOUR_BY_THREE_CORNER_ASC}");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("bad", &dup_cellsize, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));
    let interleaved_header = format!("{FOUR_BY_THREE_CORNER_ASC}cellsize 25\n");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "bad",
            &interleaved_header,
            96.0,
            11.0
        ),
        Err(LevelError::Malformed(_))
    ));

    // 5. Points outside the sampled cell-center extent (including lower-left cell corner).
    let (level, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "bounds_check",
        FOUR_BY_THREE_CORNER_ASC,
        96.0,
        11.0,
    )
    .unwrap();
    let outside_source_points = [
        [100.0, 200.0], // lower-left corner is half a cell outside sample center [112.5, 212.5]
        [112.499, 237.5], // west of min_x
        [187.501, 237.5], // east of max_x
        [137.5, 212.499], // south of min_y
        [137.5, 262.501], // north of max_y
    ];
    for pt in outside_source_points {
        assert!(matches!(
            reg.source_to_level_xz(pt),
            Err(LevelError::OutOfRange(_))
        ));
        assert!(matches!(
            reg.source_to_normalized(pt),
            Err(LevelError::OutOfRange(_))
        ));
        assert!(matches!(
            reg.sample_level_height_at_source(&level, pt),
            Err(LevelError::OutOfRange(_))
        ));
        assert!(matches!(
            reg.locate_source_on_level(&level, pt),
            Err(LevelError::OutOfRange(_))
        ));
    }

    for pt in [[-48.001, 0.0], [48.001, 0.0], [0.0, -48.001], [0.0, 48.001]] {
        assert!(matches!(
            reg.level_xz_to_source(pt),
            Err(LevelError::OutOfRange(_))
        ));
        assert!(matches!(
            reg.sample_level_height_at_level_xz(&level, pt),
            Err(LevelError::OutOfRange(_))
        ));
    }

    // Non-finite query points.
    assert!(matches!(
        reg.source_to_level_xz([f64::NAN, 237.5]),
        Err(LevelError::NonFinite(_))
    ));
    assert!(matches!(
        reg.level_xz_to_source([0.0, f64::INFINITY]),
        Err(LevelError::NonFinite(_))
    ));

    // Invalid GridRegistration construction & mismatched/missing heightfield on level.
    assert!(matches!(
        GridRegistration::new(1, 3, 112.5, 212.5, 25.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        GridRegistration::new(4, 3, 112.5, 212.5, 0.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));

    let empty_level = PlayableLevel::new("no_hf");
    assert!(matches!(
        reg.locate_source_on_level(&empty_level, [137.5, 237.5]),
        Err(LevelError::Malformed(_))
    ));

    let mut wrong_world = level.clone();
    wrong_world.terrain_world_size = 128.0;
    assert!(matches!(
        reg.locate_source_on_level(&wrong_world, [137.5, 237.5]),
        Err(LevelError::OutOfRange(_))
    ));

    let bad_hf = TerrainHeightfield {
        ncols: 2,
        nrows: 2,
        heights: vec![1.0, f32::NAN, 2.0, 3.0],
    };
    assert!(matches!(
        reg.sample_heightfield_at_source(&bad_hf, [137.5, 237.5]),
        Err(LevelError::NonFinite(_))
    ));
}
