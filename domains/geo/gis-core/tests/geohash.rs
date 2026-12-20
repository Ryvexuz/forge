//! Comprehensive tests for `gis_core::geohash`.

use gis_core::geohash::{
    Dir, GeoCell, GeohashError, MAX_COVERING_CELLS, MAX_PRECISION, MIN_PRECISION, bounds, covering,
    decode, encode, neighbor, neighbors,
};

/// Simple deterministic xorshift64 PRNG for reproducible tests across platforms.
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Returns a uniform float in `[0.0, 1.0)`.
    fn next_unit(&mut self) -> f64 {
        let top53 = self.next_u64() >> 11;
        (top53 as f64) * (1.0 / (1u64 << 53) as f64)
    }

    /// Returns a float in `[min, max)`.
    fn next_range(&mut self, min: f64, max: f64) -> f64 {
        min + self.next_unit() * (max - min)
    }
}

#[test]
fn encode_known_vector_jutland() {
    let hash = encode(57.64911, 10.40744, 11).unwrap();
    assert_eq!(hash, "u4pruydqqvj");
    assert_eq!(encode(57.64911, 10.40744, 5).unwrap(), "u4pru");
    assert_eq!(encode(57.64911, 10.40744, 1).unwrap(), "u");
}

#[test]
fn encode_known_vector_origin() {
    let expected = "s00000000000";
    for p in MIN_PRECISION..=MAX_PRECISION {
        let h = encode(0.0, 0.0, p).unwrap();
        assert_eq!(h, &expected[..p]);
    }
}

#[test]
fn encode_known_vector_corners() {
    assert_eq!(encode(-90.0, -180.0, 12).unwrap(), "000000000000");
    assert_eq!(encode(90.0, 180.0, 12).unwrap(), "zzzzzzzzzzzz");
}

#[test]
fn round_trip_500_seeded_points_all_precisions() {
    let mut rng = XorShift64::new(0xDEAD_BEEF_CAFE_BABE);
    let points: Vec<(f64, f64)> = (0..500)
        .map(|_| (rng.next_range(-90.0, 90.0), rng.next_range(-180.0, 180.0)))
        .collect();

    for &(lat, lon) in &points {
        for p in MIN_PRECISION..=MAX_PRECISION {
            let hash = encode(lat, lon, p).unwrap();
            assert_eq!(hash.len(), p);

            let (min_lat, min_lon, max_lat, max_lon) = bounds(&hash).unwrap();
            assert!(
                min_lat <= lat && lat <= max_lat,
                "lat {lat} not in [{min_lat}, {max_lat}] for {hash}"
            );
            assert!(
                min_lon <= lon && lon <= max_lon,
                "lon {lon} not in [{min_lon}, {max_lon}] for {hash}"
            );

            let cell: GeoCell = decode(&hash).unwrap();
            assert!((cell.lat - lat).abs() <= cell.lat_err);
            assert!((cell.lon - lon).abs() <= cell.lon_err);
            assert_eq!(min_lat, cell.lat - cell.lat_err);
            assert_eq!(max_lat, cell.lat + cell.lat_err);
            assert_eq!(min_lon, cell.lon - cell.lon_err);
            assert_eq!(max_lon, cell.lon + cell.lon_err);

            // Re-encoding the decoded center reproduces the exact hash.
            let reencoded = encode(cell.lat, cell.lon, p).unwrap();
            assert_eq!(reencoded, hash);
        }
    }
}

#[test]
fn decode_center_reencodes_to_same_hash_on_special_cells() {
    let hashes = [
        "0",
        "z",
        "s",
        "gbsuv",
        "u4pruydqqvj",
        "000000000000",
        "zzzzzzzzzzzz",
        "7zzzzzzzzzzz",
        "bpbpbpbpbpbp",
        "h00000000000",
    ];
    for hash in hashes {
        let cell = decode(hash).unwrap();
        assert_eq!(encode(cell.lat, cell.lon, hash.len()).unwrap(), hash);
    }
}

#[test]
fn prefix_property_across_all_precisions() {
    let mut rng = XorShift64::new(0x1234_5678_9ABC_DEF0);
    for _ in 0..200 {
        let lat = rng.next_range(-90.0, 90.0);
        let lon = rng.next_range(-180.0, 180.0);
        let full = encode(lat, lon, MAX_PRECISION).unwrap();
        for p in MIN_PRECISION..MAX_PRECISION {
            let short = encode(lat, lon, p).unwrap();
            assert!(
                full.starts_with(&short),
                "expected {short} to be a prefix of {full}"
            );
        }
    }
}

#[test]
fn bounds_width_halves_per_bit_across_precisions() {
    let full = "u4pruydqqvjk";
    let mut prev_lat_w = 180.0_f64;
    let mut prev_lon_w = 360.0_f64;

    for p in MIN_PRECISION..=MAX_PRECISION {
        let (min_lat, min_lon, max_lat, max_lon) = bounds(&full[..p]).unwrap();
        let lat_w = max_lat - min_lat;
        let lon_w = max_lon - min_lon;

        // Odd precision adds 3 lon bits and 2 lat bits; even adds 2 lon bits and 3 lat bits.
        let (expected_lon_div, expected_lat_div) = if p % 2 == 1 { (8.0, 4.0) } else { (4.0, 8.0) };

        assert_eq!(lon_w, prev_lon_w / expected_lon_div);
        assert_eq!(lat_w, prev_lat_w / expected_lat_div);

        // Bounds are strictly positive and ordered.
        assert!(lat_w > 0.0 && lon_w > 0.0);
        prev_lat_w = lat_w;
        prev_lon_w = lon_w;
    }
}

#[test]
fn neighbors_gbsuv_exact_known_values() {
    // Fixed order: [N, NE, E, SE, S, SW, W, NW]
    // Odd precision (5): cell 'v' is (lon=5, lat=3) inside 'gbsu'.
    let expected = [
        "gbsvj", // N  (lon=5, lat=0 in gbsv)
        "gbsvn", // NE (lon=6, lat=0 in gbsv)
        "gbsuy", // E  (lon=6, lat=3 in gbsu)
        "gbsuw", // SE (lon=6, lat=2 in gbsu)
        "gbsut", // S  (lon=5, lat=2 in gbsu)
        "gbsus", // SW (lon=4, lat=2 in gbsu)
        "gbsuu", // W  (lon=4, lat=3 in gbsu)
        "gbsvh", // NW (lon=4, lat=0 in gbsv)
    ];
    let got = neighbors("gbsuv").unwrap();
    assert_eq!(got, expected);

    // Verify exact geometric adjacency (shared edge or corner) for all 8 neighbors.
    let (c_min_lat, c_min_lon, c_max_lat, c_max_lon) = bounds("gbsuv").unwrap();
    let expected_edges = [
        (Some(c_max_lat), None, None, None),            // N
        (Some(c_max_lat), Some(c_max_lon), None, None), // NE
        (None, Some(c_max_lon), None, None),            // E
        (None, Some(c_max_lon), Some(c_min_lat), None), // SE
        (None, None, Some(c_min_lat), None),            // S
        (None, None, Some(c_min_lat), Some(c_min_lon)), // SW
        (None, None, None, Some(c_min_lon)),            // W
        (Some(c_max_lat), None, None, Some(c_min_lon)), // NW
    ];
    for (hash, (min_lat, min_lon, max_lat, max_lon)) in got.iter().zip(expected_edges) {
        let b = bounds(hash).unwrap();
        if let Some(v) = min_lat {
            assert_eq!(b.0, v);
        }
        if let Some(v) = min_lon {
            assert_eq!(b.1, v);
        }
        if let Some(v) = max_lat {
            assert_eq!(b.2, v);
        }
        if let Some(v) = max_lon {
            assert_eq!(b.3, v);
        }
    }
}

#[test]
fn neighbor_matches_neighbors_array_for_each_dir() {
    let all = neighbors("u4pruyd").unwrap();
    for (dir, expected) in Dir::ALL.into_iter().zip(all.iter()) {
        assert_eq!(&neighbor("u4pruyd", dir).unwrap(), expected);
    }
}

#[test]
fn neighbor_inverse_directions_round_trip() {
    let inverses = [
        (Dir::N, Dir::S),
        (Dir::S, Dir::N),
        (Dir::E, Dir::W),
        (Dir::W, Dir::E),
        (Dir::NE, Dir::SW),
        (Dir::SW, Dir::NE),
        (Dir::NW, Dir::SE),
        (Dir::SE, Dir::NW),
    ];
    let samples = ["s0000", "u4pru", "gbsuv", "9q8yyk"];
    for h in samples {
        for (a, b) in inverses {
            let stepped = neighbor(h, a).unwrap();
            assert_ne!(stepped, h);
            let back = neighbor(&stepped, b).unwrap();
            assert_eq!(back, h);
        }
    }
}

#[test]
fn neighbor_antimeridian_wrap_east_and_west() {
    let east_edge = encode(0.0, 180.0, 5).unwrap();
    let west_edge = encode(0.0, -180.0, 5).unwrap();

    let (e_min_lat, _, e_max_lat, e_max_lon) = bounds(&east_edge).unwrap();
    let (w_min_lat, w_min_lon, w_max_lat, _) = bounds(&west_edge).unwrap();
    assert_eq!(e_max_lon, 180.0);
    assert_eq!(w_min_lon, -180.0);
    assert_eq!(e_min_lat, w_min_lat);
    assert_eq!(e_max_lat, w_max_lat);

    // Stepping east from +180 wraps to -180, and west from -180 wraps to +180.
    assert_eq!(neighbor(&east_edge, Dir::E).unwrap(), west_edge);
    assert_eq!(neighbor(&west_edge, Dir::W).unwrap(), east_edge);

    // Intercardinal wrap across the antimeridian preserves vertical neighbor relationship.
    let ne = neighbor(&east_edge, Dir::NE).unwrap();
    assert_eq!(ne, neighbor(&west_edge, Dir::N).unwrap());
    let sw = neighbor(&west_edge, Dir::SW).unwrap();
    assert_eq!(sw, neighbor(&east_edge, Dir::S).unwrap());
}

#[test]
fn neighbor_polar_north_edge_returns_error() {
    let north = encode(90.0, 10.0, 4).unwrap();
    assert_eq!(bounds(&north).unwrap().2, 90.0);

    assert_eq!(neighbor(&north, Dir::N), Err(GeohashError::PolarEdge));
    assert_eq!(neighbor(&north, Dir::NE), Err(GeohashError::PolarEdge));
    assert_eq!(neighbor(&north, Dir::NW), Err(GeohashError::PolarEdge));
    assert_eq!(neighbors(&north), Err(GeohashError::PolarEdge));

    // Non-polar steps from the north row remain valid.
    assert!(neighbor(&north, Dir::E).is_ok());
    assert!(neighbor(&north, Dir::W).is_ok());
    assert!(neighbor(&north, Dir::S).is_ok());
    assert!(neighbor(&north, Dir::SE).is_ok());
    assert!(neighbor(&north, Dir::SW).is_ok());
}

#[test]
fn neighbor_polar_south_edge_returns_error() {
    let south = encode(-90.0, -45.0, 4).unwrap();
    assert_eq!(bounds(&south).unwrap().0, -90.0);

    assert_eq!(neighbor(&south, Dir::S), Err(GeohashError::PolarEdge));
    assert_eq!(neighbor(&south, Dir::SE), Err(GeohashError::PolarEdge));
    assert_eq!(neighbor(&south, Dir::SW), Err(GeohashError::PolarEdge));
    assert_eq!(neighbors(&south), Err(GeohashError::PolarEdge));

    // Non-polar steps from the south row remain valid.
    assert!(neighbor(&south, Dir::E).is_ok());
    assert!(neighbor(&south, Dir::W).is_ok());
    assert!(neighbor(&south, Dir::N).is_ok());
    assert!(neighbor(&south, Dir::NE).is_ok());
    assert!(neighbor(&south, Dir::NW).is_ok());
}

#[test]
fn decode_is_case_insensitive() {
    let lower = "u4pruydqqvj";
    let upper = "U4PRUYDQQVJ";
    let mixed = "u4PrUyDqQvJ";

    assert_eq!(decode(upper).unwrap(), decode(lower).unwrap());
    assert_eq!(decode(mixed).unwrap(), decode(lower).unwrap());
    assert_eq!(bounds(upper).unwrap(), bounds(lower).unwrap());
    assert_eq!(
        neighbor(upper, Dir::E).unwrap(),
        neighbor(lower, Dir::E).unwrap()
    );
    assert_eq!(neighbors(mixed).unwrap(), neighbors(lower).unwrap());
}

#[test]
fn decode_rejects_invalid_chars() {
    for bad in ['a', 'i', 'l', 'o', 'A', 'I', 'L', 'O', ' ', '-', '_', 'é'] {
        let s = format!("u4{bad}ru");
        assert_eq!(decode(&s), Err(GeohashError::InvalidChar(bad)));
        assert_eq!(bounds(&s), Err(GeohashError::InvalidChar(bad)));
        assert_eq!(neighbor(&s, Dir::N), Err(GeohashError::InvalidChar(bad)));
    }
}

#[test]
fn decode_rejects_empty_and_overlong() {
    assert_eq!(decode(""), Err(GeohashError::Empty));
    assert_eq!(bounds(""), Err(GeohashError::Empty));
    assert_eq!(neighbor("", Dir::N), Err(GeohashError::Empty));
    assert_eq!(neighbors(""), Err(GeohashError::Empty));

    let too_long = "u4pruydqqvjk0";
    assert_eq!(too_long.len(), 13);
    assert_eq!(decode(too_long), Err(GeohashError::InvalidPrecision(13)));
}

#[test]
fn encode_rejects_invalid_precision() {
    assert_eq!(encode(0.0, 0.0, 0), Err(GeohashError::InvalidPrecision(0)));
    assert_eq!(
        encode(0.0, 0.0, 13),
        Err(GeohashError::InvalidPrecision(13))
    );
    assert_eq!(
        encode(0.0, 0.0, usize::MAX),
        Err(GeohashError::InvalidPrecision(usize::MAX))
    );
}

#[test]
fn encode_includes_exact_lat_90_and_lon_180_edges() {
    let edges = [
        (90.0, 0.0),
        (-90.0, 0.0),
        (0.0, 180.0),
        (0.0, -180.0),
        (90.0, -180.0),
        (-90.0, 180.0),
        (90.0, 180.0),
        (-90.0, -180.0),
    ];
    for &(lat, lon) in &edges {
        let h = encode(lat, lon, 7).unwrap();
        let (min_lat, min_lon, max_lat, max_lon) = bounds(&h).unwrap();
        assert!(min_lat <= lat && lat <= max_lat);
        assert!(min_lon <= lon && lon <= max_lon);
    }
}

#[test]
fn encode_rejects_out_of_range_and_non_finite() {
    assert_eq!(encode(f64::NAN, 0.0, 5), Err(GeohashError::NonFinite));
    assert_eq!(encode(0.0, f64::NAN, 5), Err(GeohashError::NonFinite));
    assert_eq!(encode(f64::INFINITY, 0.0, 5), Err(GeohashError::NonFinite));
    assert_eq!(
        encode(0.0, f64::NEG_INFINITY, 5),
        Err(GeohashError::NonFinite)
    );

    assert_eq!(encode(90.0001, 0.0, 5), Err(GeohashError::OutOfRange));
    assert_eq!(encode(-90.0001, 0.0, 5), Err(GeohashError::OutOfRange));
    assert_eq!(encode(0.0, 180.0001, 5), Err(GeohashError::OutOfRange));
    assert_eq!(encode(0.0, -180.0001, 5), Err(GeohashError::OutOfRange));
}

#[test]
fn covering_tiny_box_is_single_cell() {
    let center_hash = encode(51.5074, -0.1278, 5).unwrap();
    let cell = decode(&center_hash).unwrap();
    let eps_lat = cell.lat_err * 0.1;
    let eps_lon = cell.lon_err * 0.1;

    let cover = covering(
        cell.lat - eps_lat,
        cell.lon - eps_lon,
        cell.lat + eps_lat,
        cell.lon + eps_lon,
        5,
    )
    .unwrap();
    assert_eq!(cover, vec![center_hash]);
}

#[test]
fn covering_point_box_is_single_cell() {
    let h = encode(37.7749, -122.4194, 8).unwrap();
    let cover = covering(37.7749, -122.4194, 37.7749, -122.4194, 8).unwrap();
    assert_eq!(cover, vec![h]);
}

#[test]
fn covering_known_boxes_exact_counts_sorted_and_deduped() {
    // Precision 1 has 8x4 = 32 cells covering the globe.
    let p1 = covering(-90.0, -180.0, 90.0, 180.0, 1).unwrap();
    assert_eq!(p1.len(), 32);
    let mut p1_sorted = p1.clone();
    p1_sorted.sort();
    p1_sorted.dedup();
    assert_eq!(p1, p1_sorted);

    // Precision 2 has 32x32 = 1024 cells covering the globe.
    let p2 = covering(-90.0, -180.0, 90.0, 180.0, 2).unwrap();
    assert_eq!(p2.len(), 1024);

    // Precision 1 inner box strictly inside cell "s" ([0, 45) x [0, 45)).
    let single = covering(1.0, 1.0, 44.0, 44.0, 1).unwrap();
    assert_eq!(single, vec!["s"]);

    // Known 2x2 block inside precision 1: lat in [1, 89], lon in [1, 89].
    let block = covering(1.0, 1.0, 89.0, 89.0, 1).unwrap();
    assert_eq!(block, vec!["s", "t", "u", "v"]);

    // Every corner and sampled interior point encodes to a cell in the covering.
    for lat in [1.0, 22.5, 45.0, 67.5, 89.0] {
        for lon in [1.0, 22.5, 45.0, 67.5, 89.0] {
            let h = encode(lat, lon, 1).unwrap();
            assert!(block.binary_search(&h).is_ok());
        }
    }
}

#[test]
fn covering_limit_error_and_exact_boundary() {
    // Full globe at precision 3 has 32^3 = 32,768 cells > 10,000.
    assert_eq!(
        covering(-90.0, -180.0, 90.0, 180.0, 3),
        Err(GeohashError::TooManyCells)
    );

    // Build an exact 100x100 cell box at precision 5 (max allowed).
    let origin = encode(0.0, 0.0, 5).unwrap();
    let (lat0, lon0, _, _) = bounds(&origin).unwrap();
    let cell = decode(&origin).unwrap();
    let dlat = cell.lat_err * 2.0;
    let dlon = cell.lon_err * 2.0;

    let max_lat = lat0 + dlat * 99.5;
    let max_lon = lon0 + dlon * 99.5;
    let ok = covering(lat0, lon0, max_lat, max_lon, 5).unwrap();
    assert_eq!(ok.len(), MAX_COVERING_CELLS);

    // Extending longitude by one more cell gives 100x101 = 10,100 > 10,000.
    assert_eq!(
        covering(lat0, lon0, max_lat, max_lon + dlon, 5),
        Err(GeohashError::TooManyCells)
    );
}

#[test]
fn covering_rejects_invalid_inputs() {
    assert_eq!(
        covering(0.0, 0.0, 1.0, 1.0, 0),
        Err(GeohashError::InvalidPrecision(0))
    );
    assert_eq!(
        covering(0.0, 0.0, 1.0, 1.0, 13),
        Err(GeohashError::InvalidPrecision(13))
    );
    assert_eq!(
        covering(f64::NAN, 0.0, 1.0, 1.0, 3),
        Err(GeohashError::NonFinite)
    );
    assert_eq!(
        covering(0.0, 0.0, 1.0, f64::INFINITY, 3),
        Err(GeohashError::NonFinite)
    );
    assert_eq!(
        covering(-91.0, 0.0, 1.0, 1.0, 3),
        Err(GeohashError::OutOfRange)
    );
    assert_eq!(
        covering(0.0, 0.0, 1.0, 181.0, 3),
        Err(GeohashError::OutOfRange)
    );
    // Inverted bounding boxes are rejected.
    assert_eq!(
        covering(10.0, 0.0, 5.0, 1.0, 3),
        Err(GeohashError::OutOfRange)
    );
    assert_eq!(
        covering(0.0, 10.0, 1.0, 5.0, 3),
        Err(GeohashError::OutOfRange)
    );
}

#[test]
fn determinism_repeated_calls_identical() {
    let first_hash = encode(48.8566, 2.3522, 9).unwrap();
    let first_cell = decode(&first_hash).unwrap();
    let first_bounds = bounds(&first_hash).unwrap();
    let first_neighbors = neighbors(&first_hash).unwrap();
    let first_covering = covering(48.8, 2.3, 48.9, 2.4, 5).unwrap();

    for _ in 0..5 {
        assert_eq!(encode(48.8566, 2.3522, 9).unwrap(), first_hash);
        assert_eq!(decode(&first_hash).unwrap(), first_cell);
        assert_eq!(bounds(&first_hash).unwrap(), first_bounds);
        assert_eq!(neighbors(&first_hash).unwrap(), first_neighbors);
        assert_eq!(covering(48.8, 2.3, 48.9, 2.4, 5).unwrap(), first_covering);
    }
}

#[test]
fn negative_zero_matches_positive_zero() {
    for p in MIN_PRECISION..=MAX_PRECISION {
        assert_eq!(encode(-0.0, -0.0, p).unwrap(), encode(0.0, 0.0, p).unwrap());
        assert_eq!(encode(-0.0, 0.0, p).unwrap(), encode(0.0, 0.0, p).unwrap());
        assert_eq!(encode(0.0, -0.0, p).unwrap(), encode(0.0, 0.0, p).unwrap());
    }
}

#[test]
fn error_display_messages_are_non_empty() {
    let errs = [
        GeohashError::InvalidPrecision(0),
        GeohashError::OutOfRange,
        GeohashError::NonFinite,
        GeohashError::Empty,
        GeohashError::InvalidChar('a'),
        GeohashError::PolarEdge,
        GeohashError::TooManyCells,
    ];
    for e in errs {
        assert!(!e.to_string().is_empty());
    }
}
