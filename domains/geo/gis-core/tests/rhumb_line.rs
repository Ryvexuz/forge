use gis_core::rhumb_line::{
    EARTH_RADIUS_M, LatLon, RhumbError, rhumb_bearing, rhumb_destination, rhumb_distance,
    rhumb_midpoint,
};
use std::f64::consts::PI;

fn haversine_distance_local(a: LatLon, b: LatLon, radius_m: f64) -> f64 {
    let phi1 = a.lat_deg.to_radians();
    let phi2 = b.lat_deg.to_radians();
    let dphi = phi2 - phi1;
    let dlam = (b.lon_deg - a.lon_deg).to_radians();
    let sin_dphi = (dphi / 2.0).sin();
    let sin_dlam = (dlam / 2.0).sin();
    let h = sin_dphi * sin_dphi + phi1.cos() * phi2.cos() * sin_dlam * sin_dlam;
    let c = 2.0 * h.clamp(0.0, 1.0).sqrt().asin();
    radius_m * c
}

fn lon_diff_deg(a: f64, b: f64) -> f64 {
    let mut d = (a - b) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d < -180.0 {
        d += 360.0;
    }
    d
}

fn bearing_diff_deg(a: f64, b: f64) -> f64 {
    ((a - b + 540.0).rem_euclid(360.0)) - 180.0
}

/// Deterministic SplitMix64 PRNG for reproducible seeded test pairs.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

#[test]
fn identical_points_give_zero_distance() {
    let p = LatLon::new(47.6062, -122.3321).unwrap();
    let d = rhumb_distance(p, p, EARTH_RADIUS_M).unwrap();
    assert_eq!(d, 0.0);
    let b = rhumb_bearing(p, p).unwrap();
    assert_eq!(b, 0.0);
}

#[test]
fn meridian_arc_golden_due_north_and_south() {
    let a = LatLon::new(10.0, 25.0).unwrap();
    let b = LatLon::new(45.0, 25.0).unwrap();
    let expected = EARTH_RADIUS_M * 35.0_f64.to_radians();

    let d_north = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
    assert!((d_north - expected).abs() < 1e-6);
    assert!((rhumb_bearing(a, b).unwrap() - 0.0).abs() < 1e-12);

    let d_south = rhumb_distance(b, a, EARTH_RADIUS_M).unwrap();
    assert!((d_south - expected).abs() < 1e-6);
    assert!((rhumb_bearing(b, a).unwrap() - 180.0).abs() < 1e-12);
}

#[test]
fn equator_east_west_golden() {
    let a = LatLon::new(0.0, -10.0).unwrap();
    let b = LatLon::new(0.0, 20.0).unwrap();
    let expected = EARTH_RADIUS_M * 30.0_f64.to_radians();

    assert!((rhumb_distance(a, b, EARTH_RADIUS_M).unwrap() - expected).abs() < 1e-6);
    assert!((rhumb_bearing(a, b).unwrap() - 90.0).abs() < 1e-12);
    assert!((rhumb_bearing(b, a).unwrap() - 270.0).abs() < 1e-12);
}

#[test]
fn sixty_degree_latitude_east_west_golden() {
    let a = LatLon::new(60.0, 0.0).unwrap();
    let b = LatLon::new(60.0, 90.0).unwrap();
    // cos(60°) == 0.5 exactly, so 90° along 60°N is (π/4) * R.
    let expected = EARTH_RADIUS_M * 60.0_f64.to_radians().cos() * (PI / 2.0);

    let d = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
    assert!((d - expected).abs() < 1e-6);
    assert!((rhumb_bearing(a, b).unwrap() - 90.0).abs() < 1e-12);
    assert!((rhumb_bearing(b, a).unwrap() - 270.0).abs() < 1e-12);
}

#[test]
fn veness_reference_dover_to_calais() {
    let dover = LatLon::new(51.127, 1.338).unwrap();
    let calais = LatLon::new(50.964, 1.853).unwrap();

    let dist_m = rhumb_distance(dover, calais, EARTH_RADIUS_M).unwrap();
    let bearing = rhumb_bearing(dover, calais).unwrap();

    // Veness reference: ~40.31 km (40,308 m) and ~116.7°
    assert!((dist_m - 40_307.8).abs() < 5.0, "dist_m = {dist_m}");
    assert!((bearing - 116.722).abs() < 0.01, "bearing = {bearing}");
}

#[test]
fn distance_is_symmetric() {
    let pairs = [
        (
            LatLon::new(51.127, 1.338).unwrap(),
            LatLon::new(50.964, 1.853).unwrap(),
        ),
        (
            LatLon::new(-33.8688, 151.2093).unwrap(),
            LatLon::new(35.6762, 139.6503).unwrap(),
        ),
        (
            LatLon::new(12.34, 179.5).unwrap(),
            LatLon::new(-45.67, -179.2).unwrap(),
        ),
        (
            LatLon::new(0.0, 0.0).unwrap(),
            LatLon::new(0.0, 120.0).unwrap(),
        ),
    ];
    for (a, b) in pairs {
        let dab = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
        let dba = rhumb_distance(b, a, EARTH_RADIUS_M).unwrap();
        assert_eq!(dab, dba);
    }
}

#[test]
fn reverse_bearing_differs_by_180_degrees() {
    let pairs = [
        (
            LatLon::new(51.127, 1.338).unwrap(),
            LatLon::new(50.964, 1.853).unwrap(),
        ),
        (
            LatLon::new(37.7749, -122.4194).unwrap(),
            LatLon::new(40.7128, -74.0060).unwrap(),
        ),
        (
            LatLon::new(-20.0, 175.0).unwrap(),
            LatLon::new(15.0, -170.0).unwrap(),
        ),
        (
            LatLon::new(45.0, 10.0).unwrap(),
            LatLon::new(45.0, 80.0).unwrap(),
        ),
        (
            LatLon::new(-10.0, 5.0).unwrap(),
            LatLon::new(30.0, 5.0).unwrap(),
        ),
    ];
    for (a, b) in pairs {
        let fab = rhumb_bearing(a, b).unwrap();
        let fba = rhumb_bearing(b, a).unwrap();
        assert!((0.0..360.0).contains(&fab));
        assert!((0.0..360.0).contains(&fba));
        let diff = bearing_diff_deg(fab, fba).abs();
        assert!(
            (diff - 180.0).abs() < 1e-11,
            "fab={fab}, fba={fba}, diff={diff}"
        );
    }
}

#[test]
fn destination_round_trip_fifty_seeded_pairs() {
    let mut rng = Rng(0x5EED_6261_5F00_0001);
    for i in 0..50 {
        let a = LatLon::new(rng.range(-75.0, 75.0), rng.range(-180.0, 180.0)).unwrap();
        // Keep longitude span strictly below 170° so short-way is unambiguous.
        let dlon = rng.range(-170.0, 170.0);
        let raw_lon = a.lon_deg + dlon;
        let b_lon = (raw_lon + 180.0).rem_euclid(360.0) - 180.0;
        let b = LatLon::new(rng.range(-75.0, 75.0), b_lon).unwrap();

        let brng = rhumb_bearing(a, b).unwrap();
        let dist = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
        let dest = rhumb_destination(a, brng, dist, EARTH_RADIUS_M).unwrap();

        assert!(
            (dest.lat_deg - b.lat_deg).abs() < 1e-6,
            "pair {i}: lat mismatch dest={dest:?} b={b:?}"
        );
        assert!(
            lon_diff_deg(dest.lon_deg, b.lon_deg).abs() < 1e-6,
            "pair {i}: lon mismatch dest={dest:?} b={b:?}"
        );
        assert!((-180.0..180.0).contains(&dest.lon_deg));
    }
}

#[test]
fn antimeridian_short_way_179_to_neg_179() {
    let a = LatLon::new(0.0, 179.0).unwrap();
    let b = LatLon::new(0.0, -179.0).unwrap();
    let expected = EARTH_RADIUS_M * 2.0_f64.to_radians();

    assert!((rhumb_distance(a, b, EARTH_RADIUS_M).unwrap() - expected).abs() < 1e-6);
    assert!((rhumb_bearing(a, b).unwrap() - 90.0).abs() < 1e-12);
    assert!((rhumb_bearing(b, a).unwrap() - 270.0).abs() < 1e-12);

    let mid = rhumb_midpoint(a, b).unwrap();
    assert!(mid.lat_deg.abs() < 1e-12);
    assert_eq!(mid.lon_deg, -180.0);
}

#[test]
fn longitude_normalization_range_is_half_open() {
    let start = LatLon::new(0.0, 179.0).unwrap();
    let two_deg_m = EARTH_RADIUS_M * 2.0_f64.to_radians();
    let east = rhumb_destination(start, 90.0, two_deg_m, EARTH_RADIUS_M).unwrap();
    assert!((-180.0..180.0).contains(&east.lon_deg));
    assert!((east.lon_deg - (-179.0)).abs() < 1e-9);

    let one_deg_m = EARTH_RADIUS_M * 1.0_f64.to_radians();
    let on_antimeridian = rhumb_destination(start, 90.0, one_deg_m, EARTH_RADIUS_M).unwrap();
    assert_eq!(on_antimeridian.lon_deg, -180.0);

    let start_w = LatLon::new(0.0, -179.0).unwrap();
    let west = rhumb_destination(start_w, 270.0, two_deg_m, EARTH_RADIUS_M).unwrap();
    assert!((-180.0..180.0).contains(&west.lon_deg));
    assert!((west.lon_deg - 179.0).abs() < 1e-9);
}

#[test]
fn midpoint_on_equator() {
    let a = LatLon::new(0.0, 10.0).unwrap();
    let b = LatLon::new(0.0, 50.0).unwrap();
    let mid = rhumb_midpoint(a, b).unwrap();
    assert!(mid.lat_deg.abs() < 1e-12);
    assert!((mid.lon_deg - 30.0).abs() < 1e-12);
}

#[test]
fn midpoint_splits_rhumb_distance_equally() {
    let a = LatLon::new(51.127, 1.338).unwrap();
    let b = LatLon::new(35.6762, 139.6503).unwrap();
    let mid = rhumb_midpoint(a, b).unwrap();

    let total = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
    let first = rhumb_distance(a, mid, EARTH_RADIUS_M).unwrap();
    let second = rhumb_distance(mid, b, EARTH_RADIUS_M).unwrap();

    assert!(
        (first - total / 2.0).abs() < 1e-3,
        "first={first} half={}",
        total / 2.0
    );
    assert!(
        (second - total / 2.0).abs() < 1e-3,
        "second={second} half={}",
        total / 2.0
    );
    assert!((-180.0..180.0).contains(&mid.lon_deg));
}

#[test]
fn midpoint_crosses_antimeridian_short_way() {
    let a = LatLon::new(10.0, 170.0).unwrap();
    let b = LatLon::new(20.0, -170.0).unwrap();
    let mid = rhumb_midpoint(a, b).unwrap();
    assert!((mid.lat_deg - 15.0).abs() < 1e-12);
    assert!(lon_diff_deg(mid.lon_deg, 180.0).abs() < 1.0);
    assert!((-180.0..180.0).contains(&mid.lon_deg));

    let total = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
    let first = rhumb_distance(a, mid, EARTH_RADIUS_M).unwrap();
    assert!((first - total / 2.0).abs() < 1e-3);
}

#[test]
fn rhumb_distance_geq_haversine_great_circle() {
    let mut rng = Rng(0xABCD_1234_5678_90EF);
    for _ in 0..100 {
        let a = LatLon::new(rng.range(-80.0, 80.0), rng.range(-180.0, 180.0)).unwrap();
        let b = LatLon::new(rng.range(-80.0, 80.0), rng.range(-180.0, 180.0)).unwrap();
        let d_rhumb = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
        let d_gc = haversine_distance_local(a, b, EARTH_RADIUS_M);
        assert!(
            d_rhumb + 1e-6 >= d_gc,
            "a={a:?} b={b:?}: rhumb={d_rhumb} < gc={d_gc}"
        );
    }
}

#[test]
fn pole_start_gives_polar_singularity() {
    let np = LatLon::new(90.0, 0.0).unwrap();
    let sp = LatLon::new(-90.0, 0.0).unwrap();
    let p = LatLon::new(45.0, 10.0).unwrap();

    assert_eq!(rhumb_bearing(np, p), Err(RhumbError::PolarSingularity));
    assert_eq!(rhumb_bearing(p, np), Err(RhumbError::PolarSingularity));
    assert_eq!(rhumb_bearing(sp, p), Err(RhumbError::PolarSingularity));
    assert_eq!(rhumb_bearing(p, sp), Err(RhumbError::PolarSingularity));

    assert_eq!(rhumb_midpoint(np, p), Err(RhumbError::PolarSingularity));
    assert_eq!(rhumb_midpoint(p, sp), Err(RhumbError::PolarSingularity));

    assert_eq!(
        rhumb_destination(np, 180.0, 1000.0, EARTH_RADIUS_M),
        Err(RhumbError::PolarSingularity)
    );
    assert_eq!(
        rhumb_destination(sp, 0.0, 1000.0, EARTH_RADIUS_M),
        Err(RhumbError::PolarSingularity)
    );
}

#[test]
fn destination_overshoot_past_poles_returns_polar_singularity() {
    let near_north = LatLon::new(89.0, 0.0).unwrap();
    assert_eq!(
        rhumb_destination(near_north, 0.0, 500_000.0, EARTH_RADIUS_M),
        Err(RhumbError::PolarSingularity)
    );
    assert_eq!(
        rhumb_destination(near_north, 30.0, 500_000.0, EARTH_RADIUS_M),
        Err(RhumbError::PolarSingularity)
    );

    let near_south = LatLon::new(-89.0, 0.0).unwrap();
    assert_eq!(
        rhumb_destination(near_south, 180.0, 500_000.0, EARTH_RADIUS_M),
        Err(RhumbError::PolarSingularity)
    );
}

#[test]
fn distance_involving_pole_uses_meridian_arc() {
    let np = LatLon::new(90.0, 0.0).unwrap();
    let sp = LatLon::new(-90.0, 45.0).unwrap();
    let p = LatLon::new(30.0, 120.0).unwrap();

    let pole_to_pole = rhumb_distance(np, sp, EARTH_RADIUS_M).unwrap();
    assert!((pole_to_pole - PI * EARTH_RADIUS_M).abs() < 1e-6);

    let north_to_p = rhumb_distance(np, p, EARTH_RADIUS_M).unwrap();
    assert!((north_to_p - 60.0_f64.to_radians() * EARTH_RADIUS_M).abs() < 1e-6);

    let same_pole = rhumb_distance(np, LatLon::new(90.0, 123.0).unwrap(), EARTH_RADIUS_M).unwrap();
    assert_eq!(same_pole, 0.0);
}

#[test]
fn latitude_and_longitude_range_errors() {
    assert_eq!(LatLon::new(90.0001, 0.0), Err(RhumbError::LatOutOfRange));
    assert_eq!(LatLon::new(-90.0001, 0.0), Err(RhumbError::LatOutOfRange));
    assert_eq!(LatLon::new(0.0, 180.0001), Err(RhumbError::LonOutOfRange));
    assert_eq!(LatLon::new(0.0, -180.0001), Err(RhumbError::LonOutOfRange));

    // Boundary values are accepted by LatLon::new.
    assert!(LatLon::new(90.0, 180.0).is_ok());
    assert!(LatLon::new(-90.0, -180.0).is_ok());

    // Public struct construction with out-of-range fields is still caught.
    let bad_lat = LatLon {
        lat_deg: 95.0,
        lon_deg: 0.0,
    };
    let bad_lon = LatLon {
        lat_deg: 0.0,
        lon_deg: 200.0,
    };
    let ok = LatLon {
        lat_deg: 0.0,
        lon_deg: 0.0,
    };
    assert_eq!(
        rhumb_distance(bad_lat, ok, EARTH_RADIUS_M),
        Err(RhumbError::LatOutOfRange)
    );
    assert_eq!(rhumb_bearing(ok, bad_lon), Err(RhumbError::LonOutOfRange));
    assert_eq!(rhumb_midpoint(bad_lat, ok), Err(RhumbError::LatOutOfRange));
}

#[test]
fn nan_and_infinity_return_non_finite() {
    let ok = LatLon::new(10.0, 20.0).unwrap();
    assert_eq!(LatLon::new(f64::NAN, 0.0), Err(RhumbError::NonFinite));
    assert_eq!(LatLon::new(0.0, f64::NAN), Err(RhumbError::NonFinite));
    assert_eq!(LatLon::new(f64::INFINITY, 0.0), Err(RhumbError::NonFinite));
    assert_eq!(
        LatLon::new(0.0, f64::NEG_INFINITY),
        Err(RhumbError::NonFinite)
    );

    assert_eq!(rhumb_distance(ok, ok, f64::NAN), Err(RhumbError::NonFinite));
    assert_eq!(
        rhumb_distance(ok, ok, f64::INFINITY),
        Err(RhumbError::NonFinite)
    );
    assert_eq!(
        rhumb_destination(ok, f64::NAN, 10.0, EARTH_RADIUS_M),
        Err(RhumbError::NonFinite)
    );
    assert_eq!(
        rhumb_destination(ok, 90.0, f64::NAN, EARTH_RADIUS_M),
        Err(RhumbError::NonFinite)
    );
    assert_eq!(
        rhumb_destination(ok, 90.0, f64::INFINITY, EARTH_RADIUS_M),
        Err(RhumbError::NonFinite)
    );
    assert_eq!(
        rhumb_destination(ok, 90.0, 10.0, f64::NAN),
        Err(RhumbError::NonFinite)
    );
}

#[test]
fn zero_and_negative_radius_errors() {
    let a = LatLon::new(0.0, 0.0).unwrap();
    let b = LatLon::new(1.0, 1.0).unwrap();

    assert_eq!(
        rhumb_distance(a, b, 0.0),
        Err(RhumbError::NonPositiveRadius)
    );
    assert_eq!(
        rhumb_distance(a, b, -0.0),
        Err(RhumbError::NonPositiveRadius)
    );
    assert_eq!(
        rhumb_distance(a, b, -100.0),
        Err(RhumbError::NonPositiveRadius)
    );

    assert_eq!(
        rhumb_destination(a, 90.0, 100.0, 0.0),
        Err(RhumbError::NonPositiveRadius)
    );
    assert_eq!(
        rhumb_destination(a, 90.0, 100.0, -EARTH_RADIUS_M),
        Err(RhumbError::NonPositiveRadius)
    );
}

#[test]
fn negative_distance_error() {
    let a = LatLon::new(10.0, 20.0).unwrap();
    assert_eq!(
        rhumb_destination(a, 45.0, -0.001, EARTH_RADIUS_M),
        Err(RhumbError::NegativeDistance)
    );
    assert_eq!(
        rhumb_destination(a, 45.0, -1000.0, EARTH_RADIUS_M),
        Err(RhumbError::NegativeDistance)
    );
}

#[test]
fn destination_zero_distance_returns_normalized_start() {
    let p = LatLon::new(-0.0, 180.0).unwrap();
    let dest = rhumb_destination(p, 123.0, 0.0, EARTH_RADIUS_M).unwrap();
    assert_eq!(dest.lat_deg, 0.0);
    assert_eq!(dest.lon_deg, -180.0);
}

#[test]
fn small_north_south_and_east_west_fallback_matches_cos_lat() {
    let lat = 42.0;
    let a = LatLon::new(lat, 5.0).unwrap();
    // |Δψ| << 1e-12 triggers the east-west fallback.
    let b = LatLon::new(lat + 1e-13, 6.0).unwrap();
    let expected = EARTH_RADIUS_M * lat.to_radians().cos() * 1.0_f64.to_radians();
    let d = rhumb_distance(a, b, EARTH_RADIUS_M).unwrap();
    assert!((d - expected).abs() < 1e-4, "d={d}, expected={expected}");
}

#[test]
fn error_display_messages_are_non_empty() {
    let errors = [
        RhumbError::NonFinite,
        RhumbError::LatOutOfRange,
        RhumbError::LonOutOfRange,
        RhumbError::NonPositiveRadius,
        RhumbError::NegativeDistance,
        RhumbError::PolarSingularity,
    ];
    for err in errors {
        assert!(!err.to_string().is_empty());
    }
}
