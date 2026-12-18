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
    let expected_nodata_height = 61.0_f32 / 11.0_f32;
    assert!(
        (sample - expected_nodata_height).abs() < 1e-5,
        "expected nodata replacement height {expected_nodata_height}, got {sample}"
    );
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

#[test]
fn decimal_spacing_inverse_preserves_exact_endpoints_and_roundtrips() {
    // Reproduces AR-G605 blocking #1: 2x3 grid, corner (0, 0), spacing 0.2.
    // Previously SW inverse returned y = 0.09999999999999998 < min_y (0.1).
    let dem_2x3 = "\
ncols 2
nrows 3
xllcorner 0
yllcorner 0
cellsize 0.2
10 20
30 40
50 60
";
    let (level, reg) =
        PlayableLevel::from_esri_ascii_dem_with_registration("decimal_2x3", dem_2x3, 96.0, 10.0)
            .expect("import 2x3 decimal-spacing DEM");
    let ([min_x, min_y], [max_x, max_y]) = reg.source_center_bounds();
    assert_eq!(min_x, 0.1);
    assert_eq!(min_y, 0.1);
    assert_eq!(max_y, 0.5);

    let corners = [
        ([-48.0, -48.0], [min_x, max_y], 0.0_f32, "NW"),
        ([48.0, -48.0], [max_x, max_y], 2.0_f32, "NE"),
        ([-48.0, 48.0], [min_x, min_y], 8.0_f32, "SW"),
        ([48.0, 48.0], [max_x, min_y], 10.0_f32, "SE"),
    ];
    for (lvl_xz, expected_src, expected_h, label) in corners {
        let inv = reg
            .level_xz_to_source(lvl_xz)
            .expect("inverse corner succeeds");
        assert_eq!(
            inv, expected_src,
            "{label} inverse must preserve exact endpoint"
        );
        let fwd = reg
            .source_to_level_xz(inv)
            .expect("forward accepts inverse endpoint");
        assert_eq!(
            fwd, lvl_xz,
            "{label} forward round-trip must preserve exact level corner"
        );
        let mapped = reg
            .locate_source_on_level(&level, inv)
            .expect("locate_source_on_level accepts inverse endpoint");
        assert_eq!(mapped.level_xz, lvl_xz);
        assert!(
            (mapped.height - expected_h).abs() < 1e-5,
            "{label} expected height {expected_h}, got {}",
            mapped.height
        );
    }

    // Offset non-dyadic decimal spacing (100.0 + 3 * 0.1 = 100.3 where max - min < span by 1 ULP)
    // must also preserve exact endpoints and accept all boundary-adjacent inverse points.
    let offset_reg = GridRegistration::new(4, 4, 100.0, 200.0, 0.1, 96.0)
        .expect("offset decimal spacing registration");
    let ([o_min_x, o_min_y], [o_max_x, o_max_y]) = offset_reg.source_center_bounds();
    assert_eq!(
        offset_reg.source_to_level_xz([o_min_x, o_max_y]).unwrap(),
        [-48.0, -48.0]
    );
    assert_eq!(
        offset_reg.source_to_level_xz([o_max_x, o_min_y]).unwrap(),
        [48.0, 48.0]
    );
    assert_eq!(
        offset_reg.level_xz_to_source([-48.0, 48.0]).unwrap(),
        [o_min_x, o_min_y]
    );
    assert_eq!(
        offset_reg.level_xz_to_source([48.0, -48.0]).unwrap(),
        [o_max_x, o_max_y]
    );

    let near_bounds = [
        -48.0_f64,
        (-48.0_f64).next_up(),
        -12.345,
        0.0,
        12.345,
        48.0_f64.next_down(),
        48.0_f64,
    ];
    for &lx in &near_bounds {
        for &lz in &near_bounds {
            let src = offset_reg.level_xz_to_source([lx, lz]).unwrap();
            let round = offset_reg
                .source_to_level_xz(src)
                .expect("forward must accept every inverse point");
            assert_pair_close(round, [lx, lz], 1e-10, "decimal near-bound round-trip");
        }
    }
}

#[test]
fn opt_in_importer_rejects_nonfinite_cells_while_preserving_legacy_and_finite_nodata() {
    for bad_cell in ["NaN", "inf", "-inf", "1e999", "-1e999"] {
        // Non-finite cell in an interior column.
        let dem_mid = FOUR_BY_THREE_CORNER_ASC.replace("150", bad_cell);
        assert!(
            matches!(
                PlayableLevel::from_esri_ascii_dem_with_registration("bad", &dem_mid, 96.0, 11.0),
                Err(LevelError::NonFinite(_))
            ),
            "opt-in importer must reject non-finite cell '{bad_cell}'"
        );
        // Legacy importer behavior remains unchanged (replaces non-finite cell with mean).
        assert!(
            PlayableLevel::from_esri_ascii_dem("legacy_ok", &dem_mid, 96.0, 11.0).is_ok(),
            "legacy importer must keep accepting '{bad_cell}'"
        );

        // Non-finite cell in column 0.
        let dem_col0 = FOUR_BY_THREE_CORNER_ASC.replace("140", bad_cell);
        assert!(
            matches!(
                PlayableLevel::from_esri_ascii_dem_with_registration("bad", &dem_col0, 96.0, 11.0),
                Err(LevelError::NonFinite(_))
            ),
            "opt-in importer must reject non-finite first-column cell '{bad_cell}'"
        );
    }

    // Finite NODATA_value substitution continues to work and match legacy.
    let finite_nodata = FOUR_BY_THREE_CORNER_ASC.replace("150", "-9999");
    let legacy =
        PlayableLevel::from_esri_ascii_dem("nodata_ok", &finite_nodata, 96.0, 11.0).unwrap();
    let (registered, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "nodata_ok",
        &finite_nodata,
        96.0,
        11.0,
    )
    .unwrap();
    assert_eq!(registered.to_text().unwrap(), legacy.to_text().unwrap());
    let h = reg
        .sample_level_height_at_source(&registered, [137.5, 237.5])
        .unwrap();
    assert!((h - (61.0_f32 / 11.0_f32)).abs() < 1e-5);
}

#[test]
fn constructors_reject_oversized_dimensions_and_collapsing_cell_centers() {
    // Dimension upper bound (2..=2048) enforced in public constructors.
    for (ncols, nrows) in [
        (usize::MAX, 3),
        (4, usize::MAX),
        (usize::MAX, usize::MAX),
        (2049, 3),
        (4, 2049),
    ] {
        assert!(
            matches!(
                GridRegistration::new(ncols, nrows, 0.0, 0.0, 1.0, 96.0),
                Err(LevelError::OutOfRange(_))
            ),
            "GridRegistration::new must reject {ncols}x{nrows}"
        );
        assert!(
            matches!(
                GridRegistration::from_lower_left_corner(ncols, nrows, 0.0, 0.0, 1.0, 96.0),
                Err(LevelError::OutOfRange(_))
            ),
            "GridRegistration::from_lower_left_corner must reject {ncols}x{nrows}"
        );
    }
    // Maximum allowed DEM dimension succeeds.
    let max_reg = GridRegistration::new(2048, 2048, 0.0, 0.0, 1.0, 96.0)
        .expect("2048x2048 registration succeeds");
    assert_eq!(max_reg.source_ncols(), 2048);
    assert_eq!(max_reg.source_nrows(), 2048);

    // Reproduces AR-G605 blocking #3: X origin 1e16 with spacing 1 collapses adjacent centers.
    assert!(matches!(
        GridRegistration::new(4, 3, 1e16, 0.0, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        GridRegistration::new(2, 3, 1e16, 0.0, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        GridRegistration::from_lower_left_corner(4, 3, 1e16, 0.0, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    // Collapse on Y axis as well.
    assert!(matches!(
        GridRegistration::new(3, 4, 0.0, 1e16, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    // Negative origin where |x| is largest at index 0.
    assert!(matches!(
        GridRegistration::new(4, 3, -1e16, 0.0, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    // Collapse occurring past index 1 (crosses 2^53 where ULP jumps from 1.0 to 2.0).
    let near_two_pow_53 = 9_007_199_254_740_990.0_f64;
    assert!(matches!(
        GridRegistration::new(5, 3, near_two_pow_53, 0.0, 1.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));
    // Corner-to-center half-cell shift collapses at 1e16 with spacing 2.0 (half_cell = 1.0 < ULP 2.0).
    assert!(matches!(
        GridRegistration::from_lower_left_corner(4, 3, 1e16, 0.0, 2.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));

    // Spacing 4.0 at 1e16 has distinct cell centers but ULP 2.0 (50% cell distortion), so it is rejected.
    assert!(matches!(
        GridRegistration::new(4, 3, 1e16, 1e16, 4.0, 96.0),
        Err(LevelError::OutOfRange(_))
    ));

    // Undistorted large-origin grids (ULP / cell_size <= 1e-6) succeed with strictly increasing centers.
    let ok_large = GridRegistration::new(4, 3, 1e16, 1e16, 1e7, 96.0)
        .expect("undistorted large-origin grid succeeds");
    for col in 0..3 {
        let a = ok_large.cell_center_source_xy(col, 0).unwrap();
        let b = ok_large.cell_center_source_xy(col + 1, 0).unwrap();
        assert!(b[0] > a[0]);
    }
}

#[test]
fn level_sampling_validates_against_actual_terrain_extent_without_loose_tolerance() {
    let (level, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "extent_check",
        FOUR_BY_THREE_CORNER_ASC,
        96.0,
        11.0,
    )
    .unwrap();

    // Exact match succeeds at the boundary X = 48.0 and rejects beyond it.
    assert!(
        reg.sample_level_height_at_level_xz(&level, [48.0, 0.0])
            .is_ok()
    );
    assert!(matches!(
        reg.sample_level_height_at_level_xz(&level, [48.0001, 0.0]),
        Err(LevelError::OutOfRange(_))
    ));

    // Reproduces AR-G605 blocking #4: registration world_size 96 vs level terrain_world_size 95.9995.
    let mut shrunk = level.clone();
    shrunk.terrain_world_size = 95.9995;
    assert!(matches!(
        reg.sample_level_height_at_level_xz(&shrunk, [48.0, 0.0]),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        reg.sample_level_height_at_level_xz(&shrunk, [0.0, 0.0]),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        reg.sample_level_height_at_source(&shrunk, [187.5, 212.5]),
        Err(LevelError::OutOfRange(_))
    ));
    assert!(matches!(
        reg.locate_source_on_level(&shrunk, [187.5, 212.5]),
        Err(LevelError::OutOfRange(_))
    ));

    // Slightly larger level world size is also rejected.
    let mut grown = level.clone();
    grown.terrain_world_size = 96.0005;
    assert!(matches!(
        reg.sample_level_height_at_level_xz(&grown, [0.0, 0.0]),
        Err(LevelError::OutOfRange(_))
    ));
}

#[test]
fn opt_in_importer_rejects_excess_columns_immediately() {
    // Row 0 has 4 valid cells followed by a non-finite token as an excess 5th column;
    // immediate column-bound check must fail with Malformed before parsing excess columns.
    let excess_with_nan = "\
ncols 4
nrows 2
xllcorner 100
yllcorner 200
cellsize 25
100 110 120 130 NaN
140 150 160 170
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("excess", excess_with_nan, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));

    // Very wide malformed row must be rejected immediately without allocating for all tokens.
    let mut wide_row =
        String::from("ncols 4\nnrows 2\nxllcorner 100\nyllcorner 200\ncellsize 25\n");
    for i in 0..10_000 {
        if i > 0 {
            wide_row.push(' ');
        }
        wide_row.push_str("100");
    }
    wide_row.push_str("\n140 150 160 170\n");
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration("wide", &wide_row, 96.0, 11.0),
        Err(LevelError::Malformed(_))
    ));
}

#[test]
fn rejects_distorted_large_origin_spacing_and_preserves_accurate_large_origin_ramps() {
    // Reproduces AR-G605b blocking #1: 4x2 ramp [0, 1, 2, 3], X origin 1e16, spacing 3,
    // world size 96, height scale 3. At 1e16, f64 ULP is 2.0 so centers round to
    // 1e16 + {0, 4, 6, 8}, previously mapping col 1 to level X = 0 (height 1.5) instead of -16 (height 1).
    let distorted_center_dem = "\
ncols 4
nrows 2
xllcenter 1e16
yllcenter 0
cellsize 3
0 1 2 3
0 1 2 3
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "distorted_center",
            distorted_center_dem,
            96.0,
            3.0,
        ),
        Err(LevelError::OutOfRange(_))
    ));

    let distorted_corner_dem = "\
ncols 4
nrows 2
xllcorner 1e16
yllcorner 0
cellsize 3
0 1 2 3
0 1 2 3
";
    assert!(matches!(
        PlayableLevel::from_esri_ascii_dem_with_registration(
            "distorted_corner",
            distorted_corner_dem,
            96.0,
            3.0,
        ),
        Err(LevelError::OutOfRange(_))
    ));

    // Direct constructors reject distorted spacing on X, Y, and negative large origins,
    // including cases where centers are distinct but sub-cell spacing is quantized.
    for (x, y, spacing) in [
        (1e16, 0.0, 3.0),
        (1e16, 0.0, 4.0),
        (1e16, 0.0, 100.0),
        (0.0, 1e16, 3.0),
        (-1e16, 0.0, 3.0),
    ] {
        assert!(
            matches!(
                GridRegistration::new(4, 2, x, y, spacing, 96.0),
                Err(LevelError::OutOfRange(_))
            ),
            "expected distorted spacing rejection for origin=({x}, {y}), cellsize={spacing}"
        );
    }

    // Realistic UTM-scale coordinates (10,000 km northing, 3 m spacing) map every column
    // and interior point to exact level X and ramp heights.
    let utm_dem = "\
ncols 4
nrows 2
xllcenter 500000
yllcenter 10000000
cellsize 3
0 1 2 3
0 1 2 3
";
    let (utm_level, utm_reg) =
        PlayableLevel::from_esri_ascii_dem_with_registration("utm_ramp", utm_dem, 96.0, 3.0)
            .expect("UTM-scale ramp succeeds");
    let col1_src = utm_reg.cell_center_source_xy(1, 0).unwrap();
    let col1 = utm_reg
        .locate_source_on_level(&utm_level, col1_src)
        .unwrap();
    assert_pair_close(col1.level_xz, [-16.0, -48.0], 1e-9, "UTM col 1");
    assert!(
        (col1.height - 1.0).abs() < 1e-5,
        "UTM col 1 expected height 1.0, got {}",
        col1.height
    );
    assert_pair_close(
        utm_reg.level_xz_to_source(col1.level_xz).unwrap(),
        col1_src,
        1e-7,
        "UTM col 1 inverse",
    );

    // Huge origin with proportional spacing (ULP / cell_size = 2e-7 <= 1e-6) remains accurate.
    let large_proportional_dem = "\
ncols 4
nrows 2
xllcenter 1e16
yllcenter 1e16
cellsize 1e7
0 1 2 3
0 1 2 3
";
    let (large_level, large_reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "large_proportional",
        large_proportional_dem,
        96.0,
        3.0,
    )
    .expect("large-origin proportional-spacing ramp succeeds");
    let large_col1_src = large_reg.cell_center_source_xy(1, 0).unwrap();
    let large_col1 = large_reg
        .locate_source_on_level(&large_level, large_col1_src)
        .unwrap();
    assert_pair_close(large_col1.level_xz, [-16.0, -48.0], 1e-9, "large col 1");
    assert!(
        (large_col1.height - 1.0).abs() < 1e-5,
        "large col 1 expected height 1.0, got {}",
        large_col1.height
    );
    let large_mid = large_reg
        .locate_source_on_level(&large_level, [1e16 + 1.5e7, 1e16 + 0.5e7])
        .unwrap();
    assert_pair_close(large_mid.level_xz, [0.0, 0.0], 1e-9, "large midpoint");
    assert!((large_mid.height - 1.5).abs() < 1e-5);
}

#[test]
fn retained_registration_survives_bslevel_world_size_rounding_while_enforcing_actual_bounds() {
    // Reproduces AR-G605b blocking #2: 4.0000005_f32 serializes in BSLEVEL 1 as 4.000000,
    // reopening with terrain_world_size == 4.0_f32.
    let world_size = 4.0000005_f32;
    let (level, reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "reopen_round",
        FOUR_BY_THREE_CORNER_ASC,
        world_size,
        11.0,
    )
    .expect("import with 4.0000005_f32 world size");
    assert_eq!(level.terrain_world_size, world_size);
    assert_eq!(reg.world_size(), world_size);

    let encoded = level.to_text().expect("serialize BSLEVEL 1");
    assert!(
        encoded.contains("world,reopen_round,4.000000,"),
        "expected BSLEVEL 1 to round world_size to 4.000000, got:\n{encoded}"
    );

    let scratch = foundation::native::resolve_scratch_dir(None);
    std::fs::create_dir_all(&scratch).unwrap();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let level_path = scratch.join(format!(
        "grid-reg-round-{}-{nonce}.bslevel",
        std::process::id()
    ));
    level.save_to_path(&level_path).expect("save BSLEVEL 1");
    let reopened = PlayableLevel::load_from_path(&level_path).expect("reopen BSLEVEL 1");
    std::fs::remove_file(&level_path).unwrap();
    assert_eq!(reopened.terrain_world_size, 4.0_f32);
    assert_ne!(reopened.terrain_world_size, reg.world_size());

    // Retained registration succeeds for center, interior, and reopened-boundary sampling.
    let center_h = reg
        .sample_level_height_at_level_xz(&reopened, [0.0, 0.0])
        .expect("center sampling succeeds on reopened level");
    assert!(
        (center_h - 5.5).abs() < 1e-5,
        "expected center height 5.5, got {center_h}"
    );

    let nw_h = reg
        .sample_level_height_at_level_xz(&reopened, [-2.0, -2.0])
        .expect("NW reopened boundary succeeds");
    let se_h = reg
        .sample_level_height_at_level_xz(&reopened, [2.0, 2.0])
        .expect("SE reopened boundary succeeds");
    assert!((nw_h - 0.0).abs() < 1e-5);
    assert!((se_h - 11.0).abs() < 1e-5);

    // Actual reopened terrain bounds [-2.0, +2.0] are strictly enforced: the unserialized
    // half-extent from reg.world_size() (4.0000005 / 2 > 2.0) is rejected on every side.
    let unserialized_half = f64::from(reg.world_size()) * 0.5;
    assert!(unserialized_half > 2.0);
    for oob in [
        [unserialized_half, 0.0],
        [-unserialized_half, 0.0],
        [0.0, unserialized_half],
        [0.0, -unserialized_half],
    ] {
        assert!(
            matches!(
                reg.sample_level_height_at_level_xz(&reopened, oob),
                Err(LevelError::OutOfRange(_))
            ),
            "reopened level must reject OOB point {oob:?} outside [-2.0, 2.0]"
        );
    }

    // locate_source_on_level and sample_level_height_at_source map onto reopened's actual extent.
    let nw = reg
        .locate_source_on_level(&reopened, [112.5, 262.5])
        .expect("locate NW on reopened level");
    let se = reg
        .locate_source_on_level(&reopened, [187.5, 212.5])
        .expect("locate SE on reopened level");
    let mid = reg
        .locate_source_on_level(&reopened, [137.5, 237.5])
        .expect("locate interior on reopened level");
    assert_eq!(nw.level_xz, [-2.0, -2.0]);
    assert_eq!(se.level_xz, [2.0, 2.0]);
    assert_pair_close(mid.level_xz, [-2.0 / 3.0, 0.0], 1e-12, "reopened mid xz");
    assert!((nw.height - 0.0).abs() < 1e-5);
    assert!((se.height - 11.0).abs() < 1e-5);
    assert!((mid.height - 5.0).abs() < 1e-5);
    assert!(
        reg.sample_level_height_at_level_xz(&reopened, se.level_xz)
            .is_ok()
    );
    assert!(
        (reg.sample_level_height_at_source(&reopened, [137.5, 237.5])
            .unwrap()
            - 5.0)
            .abs()
            < 1e-5
    );

    // Round-up serialization case (1.0000006_f32 -> "1.000001" -> 1.000001_f32 > original).
    let round_up_ws = 1.0000006_f32;
    let (up_level, up_reg) = PlayableLevel::from_esri_ascii_dem_with_registration(
        "reopen_round_up",
        FOUR_BY_THREE_CORNER_ASC,
        round_up_ws,
        11.0,
    )
    .unwrap();
    let up_reopened = PlayableLevel::from_text(&up_level.to_text().unwrap()).unwrap();
    assert!(up_reopened.terrain_world_size > up_reg.world_size());
    let up_half = f64::from(up_reopened.terrain_world_size) * 0.5;
    assert!(
        up_reg
            .sample_level_height_at_level_xz(&up_reopened, [0.0, 0.0])
            .is_ok()
    );
    assert!(
        up_reg
            .sample_level_height_at_level_xz(&up_reopened, [up_half, 0.0])
            .is_ok()
    );
    assert!(matches!(
        up_reg.sample_level_height_at_level_xz(&up_reopened, [up_half.next_up(), 0.0]),
        Err(LevelError::OutOfRange(_))
    ));
    let up_se = up_reg
        .locate_source_on_level(&up_reopened, [187.5, 212.5])
        .unwrap();
    assert_eq!(up_se.level_xz, [up_half, up_half]);

    // Non-matching world sizes remain strictly rejected.
    for bad_ws in [3.999999_f32, 4.000001_f32, 3.9995_f32] {
        let mut wrong = reopened.clone();
        wrong.terrain_world_size = bad_ws;
        assert!(
            matches!(
                reg.sample_level_height_at_level_xz(&wrong, [0.0, 0.0]),
                Err(LevelError::OutOfRange(_))
            ),
            "expected mismatch rejection for level terrain_world_size={bad_ws}"
        );
    }
    let exact_four_reg = GridRegistration::from_lower_left_corner(4, 3, 100.0, 200.0, 25.0, 4.0)
        .expect("exact 4.0 registration");
    assert!(matches!(
        exact_four_reg.sample_level_height_at_level_xz(&level, [0.0, 0.0]),
        Err(LevelError::OutOfRange(_))
    ));
}
