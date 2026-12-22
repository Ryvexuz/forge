//! Row-parallel hillshade must be bit-identical to single-threaded evaluation.

use gis_core::terrain::compute_hillshade_with_workers;
use gis_core::{DemGrid, HillshadeParams, compute_hillshade};

const WORKERS: [usize; 7] = [0, 2, 3, 4, 7, 16, 1000];

const PARAMS: [(f64, f64, f64); 4] = [
    (315.0, 45.0, 1.0),
    (0.0, 90.0, 2.5),
    (123.4, 5.0, 7.0),
    (-45.0, 0.0, 0.3),
];

fn params() -> impl Iterator<Item = HillshadeParams> {
    PARAMS
        .into_iter()
        .map(|(azimuth_deg, altitude_deg, z_factor)| HillshadeParams {
            azimuth_deg,
            altitude_deg,
            z_factor,
        })
}

/// Rough terrain whose every cell differs, so a swapped or shifted row changes the output.
fn terrain(ncols: usize, nrows: usize) -> DemGrid {
    let data = (0..ncols * nrows)
        .map(|i| {
            let (col, row) = ((i % ncols) as f64, (i / ncols) as f64);
            800.0
                + 120.0 * (col * 0.37).sin() * (row * 0.23).cos()
                + 35.0 * (col * 1.91 + row * 2.71).sin()
                + row * 0.5
        })
        .collect();
    DemGrid {
        ncols,
        nrows,
        xllcorner: 0.0,
        yllcorner: 0.0,
        cellsize: 30.0,
        nodata: -9999.0,
        data,
    }
}

fn bits(shade: &[Option<f64>]) -> Vec<Option<u64>> {
    shade.iter().map(|v| v.map(f64::to_bits)).collect()
}

/// A cell is valid exactly when its clamped 3x3 neighbourhood holds no NODATA or non-finite value.
fn expected_validity(dem: &DemGrid) -> Vec<bool> {
    let mut valid = Vec::with_capacity(dem.data.len());
    for row in 0..dem.nrows {
        for col in 0..dem.ncols {
            let rows = row.saturating_sub(1)..=(row + 1).min(dem.nrows - 1);
            valid.push(rows.into_iter().all(|r| {
                (col.saturating_sub(1)..=(col + 1).min(dem.ncols - 1))
                    .all(|c| dem.elev_at(c, r).is_some())
            }));
        }
    }
    valid
}

fn assert_parallel_matches_sequential(dem: &DemGrid) {
    let valid = expected_validity(dem);
    for p in params() {
        let sequential = compute_hillshade_with_workers(dem, p, 1).expect("sequential");
        assert_eq!(
            sequential.iter().map(Option::is_some).collect::<Vec<_>>(),
            valid,
            "NODATA mask, {}x{}",
            dem.ncols,
            dem.nrows
        );
        let expected = bits(&sequential);
        for workers in WORKERS {
            let parallel = compute_hillshade_with_workers(dem, p, workers).expect("parallel");
            assert_eq!(
                bits(&parallel),
                expected,
                "{}x{} with {workers} workers, {p:?}",
                dem.ncols,
                dem.nrows
            );
        }
        let automatic = compute_hillshade(dem, p).expect("automatic");
        assert_eq!(bits(&automatic), expected, "default entry point, {p:?}");
    }
}

#[test]
fn rough_terrain_is_bit_exact() {
    assert_parallel_matches_sequential(&terrain(97, 83));
}

#[test]
fn large_dem_through_the_default_entry_point_is_bit_exact() {
    // Big enough for `compute_hillshade` to use several workers on a multi-core host.
    let mut dem = terrain(257, 191);
    for i in (0..dem.data.len()).step_by(613) {
        dem.data[i] = dem.nodata;
    }
    assert_parallel_matches_sequential(&dem);
}

#[test]
fn nodata_holes_edges_and_corners_are_bit_exact() {
    let (ncols, nrows) = (41, 29);
    let mut dem = terrain(ncols, nrows);
    // The four corners and a cell on each edge.
    for (col, row) in [
        (0, 0),
        (ncols - 1, 0),
        (0, nrows - 1),
        (ncols - 1, nrows - 1),
        (17, 0),
        (23, nrows - 1),
        (0, 11),
        (ncols - 1, 19),
    ] {
        dem.data[row * ncols + col] = dem.nodata;
    }
    // An interior block spanning several rows, and isolated non-finite cells.
    for row in 9..15 {
        for col in 12..20 {
            dem.data[row * ncols + col] = dem.nodata;
        }
    }
    dem.data[21 * ncols + 30] = f64::NAN;
    dem.data[5 * ncols + 33] = f64::INFINITY;
    assert_parallel_matches_sequential(&dem);
}

#[test]
fn all_nodata_dem_is_bit_exact() {
    let mut dem = terrain(13, 11);
    dem.data.fill(dem.nodata);
    assert_parallel_matches_sequential(&dem);
}

#[test]
fn small_and_degenerate_dems_are_bit_exact() {
    for (ncols, nrows) in [(1, 1), (1, 9), (9, 1), (2, 2), (3, 3), (2, 7), (5, 2)] {
        let mut dem = terrain(ncols, nrows);
        assert_parallel_matches_sequential(&dem);
        dem.data[ncols * nrows / 2] = dem.nodata;
        assert_parallel_matches_sequential(&dem);
    }
}

#[test]
fn errors_do_not_depend_on_worker_count() {
    let mut short = terrain(8, 8);
    short.data.pop();
    let bad_params = HillshadeParams {
        altitude_deg: 91.0,
        ..HillshadeParams::default()
    };
    for workers in [1, 4] {
        assert!(
            compute_hillshade_with_workers(&short, HillshadeParams::default(), workers).is_err()
        );
        assert!(compute_hillshade_with_workers(&terrain(8, 8), bad_params, workers).is_err());
    }
}
