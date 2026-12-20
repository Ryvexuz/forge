//! Integration tests for `gis_core::great_circle`.

use std::f64::consts::PI;

use gis_core::great_circle::{
    GreatCircleError, LatLon, MAX_DENSIFY_SEGMENTS, MEAN_EARTH_RADIUS_M, Sphere,
    along_track_distance, central_angle_rad, cross_track_distance, densify, destination,
    final_bearing, haversine_distance, initial_bearing, intermediate, midpoint,
    normalize_bearing_deg, normalize_lon_deg,
};

fn ll(lat: f64, lon: f64) -> LatLon {
    LatLon::new(lat, lon).expect("valid test LatLon")
}

fn assert_close_m(actual: f64, expected: f64, tol_m: f64, ctx: &str) {
    let err = (actual - expected).abs();
    assert!(
        err <= tol_m,
        "{ctx}: actual={actual:.9}, expected={expected:.9}, diff={err:.9} > tol={tol_m}"
    );
}

fn assert_close_deg(actual: f64, expected: f64, tol_deg: f64, ctx: &str) {
    let mut diff = (actual - expected).abs();
    if diff > 180.0 {
        diff = 360.0 - diff;
    }
    assert!(
        diff <= tol_deg,
        "{ctx}: actual={actual:.9}, expected={expected:.9}, diff={diff:.9} > tol={tol_deg}"
    );
}

#[test]
fn known_city_pair_distances() {
    let earth = Sphere::default();

    let london = ll(51.5074, -0.1278);
    let new_york = ll(40.7128, -74.0060);
    let tokyo = ll(35.6762, 139.6503);
    let sydney = ll(-33.8688, 151.2093);
    let paris = ll(48.8566, 2.3522);
    let san_francisco = ll(37.7749, -122.4194);

    // Reference spherical / geodesic distances in metres (verified within 0.5%).
    let cases = [
        ("London-NYC", london, new_york, 5_570_222.0),
        ("Tokyo-Sydney", tokyo, sydney, 7_823_000.0),
        ("Paris-SanFrancisco", paris, san_francisco, 8_963_000.0),
    ];

    for (name, a, b, ref_m) in cases {
        let d_ab = haversine_distance(a, b, earth).unwrap();
        let d_ba = haversine_distance(b, a, earth).unwrap();
        let rel_err = (d_ab - ref_m).abs() / ref_m;
        assert!(
            rel_err < 0.005,
            "{name}: distance {d_ab:.1} m deviates from reference {ref_m:.1} m by {:.3}%",
            rel_err * 100.0
        );
        assert_close_m(d_ab, d_ba, 1e-6, &format!("{name} symmetry"));
    }
}

#[test]
fn quarter_meridian_equals_half_pi_r() {
    let earth = Sphere::default();
    let mars = Sphere::new(3_389_500.0).unwrap();
    let unit = Sphere::new(1.0).unwrap();

    let eq = ll(0.0, 0.0);
    let np = ll(90.0, 0.0);
    let sp = ll(-90.0, 42.0);

    for sphere in [earth, mars, unit] {
        let expected = 0.5 * PI * sphere.radius_m;
        assert_close_m(
            haversine_distance(eq, np, sphere).unwrap(),
            expected,
            1e-6,
            "equator to north pole",
        );
        assert_close_m(
            haversine_distance(eq, sp, sphere).unwrap(),
            expected,
            1e-6,
            "equator to south pole",
        );
    }
}

#[test]
fn antipodal_distance_equals_pi_r() {
    let earth = Sphere::default();
    let expected = PI * earth.radius_m;

    let pairs = [
        (ll(0.0, 0.0), ll(0.0, 180.0)),
        (ll(90.0, 0.0), ll(-90.0, 77.0)),
        (ll(35.6762, 139.6503), ll(-35.6762, -40.3497)),
    ];
    for (a, b) in pairs {
        let d = haversine_distance(a, b, earth).unwrap();
        assert_close_m(d, expected, 1e-4, "antipodal distance");
    }
}

#[test]
fn coincident_distance_is_zero() {
    let earth = Sphere::default();
    assert_eq!(
        haversine_distance(ll(12.34, 56.78), ll(12.34, 56.78), earth).unwrap(),
        0.0
    );
    assert_eq!(
        haversine_distance(ll(0.0, 180.0), ll(0.0, -180.0), earth).unwrap(),
        0.0
    );
    assert_eq!(
        haversine_distance(ll(90.0, 0.0), ll(90.0, 135.0), earth).unwrap(),
        0.0
    );
    assert_eq!(
        haversine_distance(ll(-90.0, -45.0), ll(-90.0, 90.0), earth).unwrap(),
        0.0
    );
}

#[test]
fn equator_bearings_90_and_270() {
    let a = ll(0.0, 0.0);
    let b = ll(0.0, 45.0);
    assert_close_deg(initial_bearing(a, b).unwrap(), 90.0, 1e-12, "eq east init");
    assert_close_deg(final_bearing(a, b).unwrap(), 90.0, 1e-12, "eq east final");
    assert_close_deg(initial_bearing(b, a).unwrap(), 270.0, 1e-12, "eq west init");
    assert_close_deg(final_bearing(b, a).unwrap(), 270.0, 1e-12, "eq west final");

    // Across antimeridian on equator
    let w = ll(0.0, 170.0);
    let e = ll(0.0, -170.0);
    assert_close_deg(initial_bearing(w, e).unwrap(), 90.0, 1e-12, "am east init");
    assert_close_deg(final_bearing(w, e).unwrap(), 90.0, 1e-12, "am east final");
    assert_close_deg(initial_bearing(e, w).unwrap(), 270.0, 1e-12, "am west init");
    assert_close_deg(final_bearing(e, w).unwrap(), 270.0, 1e-12, "am west final");
}

#[test]
fn meridian_bearings_0_and_180_including_over_pole() {
    let s = ll(10.0, 20.0);
    let n = ll(50.0, 20.0);
    assert_close_deg(initial_bearing(s, n).unwrap(), 0.0, 1e-12, "north init");
    assert_close_deg(final_bearing(s, n).unwrap(), 0.0, 1e-12, "north final");
    assert_close_deg(initial_bearing(n, s).unwrap(), 180.0, 1e-12, "south init");
    assert_close_deg(final_bearing(n, s).unwrap(), 180.0, 1e-12, "south final");

    // Great circle over the North Pole: starts heading due North, arrives heading due South.
    let p1 = ll(45.0, 0.0);
    let p2 = ll(45.0, 180.0);
    assert_close_deg(initial_bearing(p1, p2).unwrap(), 0.0, 1e-12, "over NP init");
    assert_close_deg(
        final_bearing(p1, p2).unwrap(),
        180.0,
        1e-12,
        "over NP final",
    );
}

#[test]
fn oblique_bearing_symmetry_in_northern_hemisphere() {
    let a = ll(45.0, 0.0);
    let b = ll(45.0, 90.0);
    let init_b = initial_bearing(a, b).unwrap();
    let final_b = final_bearing(a, b).unwrap();

    assert!(
        init_b > 0.0 && init_b < 90.0,
        "expected NE initial bearing, got {init_b}"
    );
    assert!(
        final_b > 90.0 && final_b < 180.0,
        "expected SE final bearing, got {final_b}"
    );
    assert_close_deg(init_b + final_b, 180.0, 1e-12, "bearing symmetry");
}

#[test]
fn destination_inverse_round_trip() {
    let earth = Sphere::default();
    let pairs = [
        (ll(51.5074, -0.1278), ll(40.7128, -74.0060)),
        (ll(35.6762, 139.6503), ll(-33.8688, 151.2093)),
        (ll(-54.8019, -68.3030), ll(64.1466, -21.9426)),
        (ll(10.0, 175.0), ll(-15.0, -172.0)),
        (ll(48.8566, 2.3522), ll(48.8575, 2.3535)), // short ~140 m hop
        (ll(78.2232, 15.6267), ll(71.2906, -156.7886)), // Arctic leg
    ];

    for (a, b) in pairs {
        let dist = haversine_distance(a, b, earth).unwrap();
        let brg = initial_bearing(a, b).unwrap();
        let recovered = destination(a, brg, dist, earth).unwrap();
        let err_m = haversine_distance(b, recovered, earth).unwrap();
        assert!(
            err_m < 1e-5,
            "round-trip error {err_m:.9} m for {a:?} -> {b:?} (recovered {recovered:?})"
        );
    }
}

#[test]
fn destination_zero_full_circumference_and_negative_distance() {
    let earth = Sphere::default();
    let start = ll(37.7749, -122.4194);

    assert_eq!(destination(start, 123.4, 0.0, earth).unwrap(), start);

    let full_loop = destination(start, 67.5, 2.0 * PI * earth.radius_m, earth).unwrap();
    assert!(
        haversine_distance(start, full_loop, earth).unwrap() < 1e-5,
        "full circumference should return to start"
    );

    let back_neg = destination(start, 45.0, -250_000.0, earth).unwrap();
    let back_rev = destination(start, 225.0, 250_000.0, earth).unwrap();
    assert!(
        haversine_distance(back_neg, back_rev, earth).unwrap() < 1e-6,
        "negative distance should equal opposite bearing"
    );
}

#[test]
fn intermediate_endpoints_f0_and_f1_exact() {
    let pairs = [
        (ll(51.5074, -0.1278), ll(40.7128, -74.0060)),
        (ll(10.0, 175.0), ll(-10.0, -175.0)),
        (ll(90.0, 0.0), ll(0.0, 45.0)),
        (ll(0.0, -180.0), ll(0.0, 90.0)),
    ];

    for (a, b) in pairs {
        assert_eq!(intermediate(a, b, 0.0).unwrap(), a);
        assert_eq!(intermediate(a, b, 1.0).unwrap(), b);
    }
}

#[test]
fn intermediate_monotonic_distances_and_collinearity() {
    let earth = Sphere::default();
    let a = ll(37.7749, -122.4194);
    let b = ll(35.6762, 139.6503);
    let total = haversine_distance(a, b, earth).unwrap();

    for f in [0.1, 0.25, 0.5, 0.75, 0.9] {
        let p = intermediate(a, b, f).unwrap();
        let d_ap = haversine_distance(a, p, earth).unwrap();
        let d_pb = haversine_distance(p, b, earth).unwrap();
        assert_close_m(d_ap, f * total, 1e-4, &format!("d(a, p) at f={f}"));
        assert_close_m(d_pb, (1.0 - f) * total, 1e-4, &format!("d(p, b) at f={f}"));

        let xt = cross_track_distance(p, a, b, earth).unwrap();
        assert_close_m(xt, 0.0, 1e-4, &format!("cross-track at f={f}"));
    }
}

#[test]
fn intermediate_coincident_returns_point() {
    let p = ll(-23.5505, -46.6333);
    assert_eq!(intermediate(p, p, 0.42).unwrap(), p);
    assert_eq!(midpoint(p, p).unwrap(), p);
}

#[test]
fn midpoint_equidistance_symmetry_and_slerp_agreement() {
    let earth = Sphere::default();
    let pairs = [
        (ll(51.5074, -0.1278), ll(40.7128, -74.0060)),
        (ll(0.0, 170.0), ll(0.0, -170.0)),
        (ll(45.0, 0.0), ll(45.0, 180.0)), // midpoint is the North Pole
        (ll(-33.8688, 151.2093), ll(35.6762, 139.6503)),
    ];

    for (a, b) in pairs {
        let m_ab = midpoint(a, b).unwrap();
        let m_ba = midpoint(b, a).unwrap();
        let s_half = intermediate(a, b, 0.5).unwrap();

        let total = haversine_distance(a, b, earth).unwrap();
        let d_am = haversine_distance(a, m_ab, earth).unwrap();
        let d_mb = haversine_distance(m_ab, b, earth).unwrap();

        assert_close_m(d_am, 0.5 * total, 1e-4, "d(a, m) == total/2");
        assert_close_m(d_mb, 0.5 * total, 1e-4, "d(m, b) == total/2");
        assert_close_m(d_am, d_mb, 1e-5, "equidistant");
        assert_eq!(m_ab, m_ba, "midpoint must be symmetric");
        assert!(
            haversine_distance(m_ab, s_half, earth).unwrap() < 1e-5,
            "midpoint should match intermediate(0.5)"
        );
    }

    // Over-pole midpoint is exact North Pole.
    let np = midpoint(ll(45.0, 0.0), ll(45.0, 180.0)).unwrap();
    assert_eq!(np.lat_deg, 90.0);
}

#[test]
fn cross_track_zero_for_on_path_points() {
    let earth = Sphere::default();
    let a = ll(51.5074, -0.1278);
    let b = ll(35.6762, 139.6503);

    assert_close_m(
        cross_track_distance(a, a, b, earth).unwrap(),
        0.0,
        1e-6,
        "at a",
    );
    assert_close_m(
        cross_track_distance(b, a, b, earth).unwrap(),
        0.0,
        1e-6,
        "at b",
    );
    assert_close_m(
        cross_track_distance(midpoint(a, b).unwrap(), a, b, earth).unwrap(),
        0.0,
        1e-5,
        "at midpoint",
    );

    // Point extended past b along the same great circle also has zero cross-track error.
    let brg = initial_bearing(a, b).unwrap();
    let dist = haversine_distance(a, b, earth).unwrap();
    let extended = destination(a, brg, dist + 500_000.0, earth).unwrap();
    assert_close_m(
        cross_track_distance(extended, a, b, earth).unwrap(),
        0.0,
        1e-4,
        "extended on-track",
    );
}

#[test]
fn cross_track_sign_convention_right_positive_left_negative() {
    let earth = Sphere::default();
    let a = ll(0.0, 0.0);
    let b = ll(0.0, 20.0); // Eastbound along equator

    let right_pt = ll(-1.0, 10.0); // South = right of Eastbound track
    let left_pt = ll(1.0, 10.0); // North = left of Eastbound track
    let one_deg_m = 1.0_f64.to_radians() * earth.radius_m;

    let xt_right = cross_track_distance(right_pt, a, b, earth).unwrap();
    let xt_left = cross_track_distance(left_pt, a, b, earth).unwrap();

    assert!(xt_right > 0.0, "right of track must be positive");
    assert!(xt_left < 0.0, "left of track must be negative");
    assert_close_m(xt_right, one_deg_m, 1e-5, "right magnitude");
    assert_close_m(xt_left, -one_deg_m, 1e-5, "left magnitude");

    // Reversing track direction flips sign identically.
    let xt_right_rev = cross_track_distance(right_pt, b, a, earth).unwrap();
    assert_close_m(xt_right_rev, -xt_right, 1e-6, "reversed track flips sign");
}

#[test]
fn along_track_distance_ahead_behind_and_off_track() {
    let earth = Sphere::default();
    let a = ll(0.0, 0.0);
    let b = ll(0.0, 20.0);
    let deg_m = 1.0_f64.to_radians() * earth.radius_m;

    assert_close_m(
        along_track_distance(a, a, b, earth).unwrap(),
        0.0,
        1e-6,
        "at start",
    );
    assert_close_m(
        along_track_distance(b, a, b, earth).unwrap(),
        20.0 * deg_m,
        1e-5,
        "at end",
    );
    assert_close_m(
        along_track_distance(ll(5.0, 10.0), a, b, earth).unwrap(),
        10.0 * deg_m,
        1e-5,
        "off-track abeam 10 deg",
    );
    assert_close_m(
        along_track_distance(ll(-3.0, -7.0), a, b, earth).unwrap(),
        -7.0 * deg_m,
        1e-5,
        "behind start is negative",
    );
    assert_close_m(
        along_track_distance(ll(2.0, 35.0), a, b, earth).unwrap(),
        35.0 * deg_m,
        1e-5,
        "past end is > path length",
    );
}

#[test]
fn cross_and_along_track_spherical_pythagoras() {
    let earth = Sphere::default();
    let a = ll(51.5074, -0.1278);
    let b = ll(40.7128, -74.0060);
    let p = ll(55.0, -30.0);

    let d13 = haversine_distance(a, p, earth).unwrap() / earth.radius_m;
    let dxt = cross_track_distance(p, a, b, earth).unwrap() / earth.radius_m;
    let dat = along_track_distance(p, a, b, earth).unwrap() / earth.radius_m;

    // Spherical law of cosines for a right spherical triangle: cos(c) = cos(a) * cos(b).
    let lhs = d13.cos();
    let rhs = dat.cos() * dxt.cos();
    assert!(
        (lhs - rhs).abs() < 1e-12,
        "spherical Pythagoras mismatch: cos(d13)={lhs}, cos(dat)*cos(dxt)={rhs}"
    );
}

#[test]
fn antimeridian_crossing_all_operations() {
    let earth = Sphere::default();
    let west = ll(10.0, 175.0);
    let east = ll(10.0, -175.0);

    let dist = haversine_distance(west, east, earth).unwrap();
    // 10 deg at lat 10 deg is ~1,095 km (definitely not the 350 deg wrap-around ~38,300 km).
    assert!(
        dist > 1_000_000.0 && dist < 1_200_000.0,
        "antimeridian distance should be ~1,095 km, got {dist}"
    );

    let brg = initial_bearing(west, east).unwrap();
    assert!(
        (85.0..95.0).contains(&brg),
        "expected eastbound bearing across antimeridian, got {brg}"
    );

    let mid = midpoint(west, east).unwrap();
    assert_close_deg(mid.lon_deg, 180.0, 1e-12, "midpoint on antimeridian");
    assert!(
        mid.lat_deg > 10.0,
        "northern hemisphere arc curves poleward"
    );

    // Destination crossing 180 -> negative western longitude
    let step_deg_m = 2.0_f64.to_radians() * earth.radius_m;
    let crossed = destination(ll(0.0, 179.0), 90.0, step_deg_m, earth).unwrap();
    assert_close_deg(crossed.lat_deg, 0.0, 1e-12, "crossed lat");
    assert_close_deg(crossed.lon_deg, -179.0, 1e-12, "crossed lon");

    // Densify across antimeridian stays short and obeys segment bound.
    let max_seg = 100_000.0;
    let path = densify(west, east, max_seg, earth).unwrap();
    assert_eq!(path.first().copied(), Some(west));
    assert_eq!(path.last().copied(), Some(east));
    assert!(path.len() >= 12 && path.len() <= 15);
    for seg in path.windows(2) {
        let seg_len = haversine_distance(seg[0], seg[1], earth).unwrap();
        assert!(seg_len <= max_seg + 1e-5, "segment too long: {seg_len}");
    }
}

#[test]
fn pole_start_and_pole_arrival() {
    let earth = Sphere::default();
    let q = 0.5 * PI * earth.radius_m;

    let np = ll(90.0, 0.0);
    let sp = ll(-90.0, 0.0);

    // Departing North Pole in cardinal bearings reaches the 4 equatorial quadrant points.
    let expected_np = [
        (0.0, ll(0.0, 180.0)),
        (90.0, ll(0.0, 90.0)),
        (180.0, ll(0.0, 0.0)),
        (270.0, ll(0.0, -90.0)),
    ];
    for (brg, exp) in expected_np {
        let got = destination(np, brg, q, earth).unwrap();
        assert!(
            haversine_distance(got, exp, earth).unwrap() < 1e-5,
            "NP bearing {brg}: expected {exp:?}, got {got:?}"
        );
        // Round-trip via initial_bearing from pole
        let inv_brg = initial_bearing(np, exp).unwrap();
        assert_close_deg(inv_brg, brg, 1e-12, &format!("NP inverse bearing {brg}"));
    }

    // Departing South Pole in cardinal bearings
    let expected_sp = [
        (0.0, ll(0.0, 0.0)),
        (90.0, ll(0.0, 90.0)),
        (180.0, ll(0.0, 180.0)),
        (270.0, ll(0.0, -90.0)),
    ];
    for (brg, exp) in expected_sp {
        let got = destination(sp, brg, q, earth).unwrap();
        assert!(
            haversine_distance(got, exp, earth).unwrap() < 1e-5,
            "SP bearing {brg}: expected {exp:?}, got {got:?}"
        );
        let inv_brg = initial_bearing(sp, exp).unwrap();
        assert_close_deg(inv_brg, brg, 1e-12, &format!("SP inverse bearing {brg}"));
    }

    // Arriving at North Pole from any non-pole point has bearing 0 (due North).
    let eq_45 = ll(0.0, 45.0);
    assert_close_deg(initial_bearing(eq_45, np).unwrap(), 0.0, 1e-12, "to NP");
    let reached_np = destination(eq_45, 0.0, q, earth).unwrap();
    assert_eq!(reached_np.lat_deg, 90.0);

    // Cross-track and along-track on a meridian starting at North Pole.
    let xt = cross_track_distance(ll(0.0, 90.0), np, ll(0.0, 0.0), earth).unwrap();
    // Moving South along meridian 0 from NP: lon +90 E is to the left (negative).
    assert_close_m(xt, -q, 1e-4, "cross-track relative to meridian from NP");
    let at = along_track_distance(ll(45.0, 0.0), np, ll(0.0, 0.0), earth).unwrap();
    assert_close_m(at, 0.5 * q, 1e-4, "along-track on meridian from NP");
}

#[test]
fn densify_segment_bound_and_endpoint_exactness() {
    let earth = Sphere::default();
    let london = ll(51.5074, -0.1278);
    let tokyo = ll(35.6762, 139.6503);
    let total = haversine_distance(london, tokyo, earth).unwrap();

    for max_seg in [500_000.0, 100_000.0] {
        let pts = densify(london, tokyo, max_seg, earth).unwrap();
        assert_eq!(pts.first().copied(), Some(london), "exact start endpoint");
        assert_eq!(pts.last().copied(), Some(tokyo), "exact end endpoint");

        let expected_segments = (total / max_seg).ceil() as usize;
        assert_eq!(pts.len(), expected_segments + 1);

        let mut sum = 0.0;
        for seg in pts.windows(2) {
            let len = haversine_distance(seg[0], seg[1], earth).unwrap();
            assert!(
                len <= max_seg + 1e-5,
                "segment length {len} exceeds bound {max_seg}"
            );
            sum += len;
        }
        assert_close_m(sum, total, 1e-3, "sum of densified segments == total");

        for &pt in &pts {
            let xt = cross_track_distance(pt, london, tokyo, earth).unwrap();
            assert_close_m(xt, 0.0, 1e-4, "densified point lies on great circle");
        }
    }
}

#[test]
fn densify_short_and_coincident() {
    let earth = Sphere::default();
    let a = ll(40.0, -74.0);
    let b = ll(40.01, -74.0);

    // Distance (~1.1 km) < max_segment_m (10 km) -> exact 2-point polyline [a, b].
    let short = densify(a, b, 10_000.0, earth).unwrap();
    assert_eq!(short, vec![a, b]);

    // Coincident endpoints -> single point [a].
    let coinc = densify(a, a, 1_000.0, earth).unwrap();
    assert_eq!(coinc, vec![a]);
}

#[test]
fn lon_and_bearing_normalization_and_lat_validation() {
    assert_eq!(normalize_lon_deg(0.0).unwrap(), 0.0);
    assert_eq!(
        normalize_lon_deg(-0.0).unwrap().to_bits(),
        0.0_f64.to_bits()
    );
    assert_eq!(normalize_lon_deg(180.0).unwrap(), 180.0);
    assert_eq!(normalize_lon_deg(-180.0).unwrap(), 180.0);
    assert_eq!(normalize_lon_deg(360.0).unwrap(), 0.0);
    assert_eq!(normalize_lon_deg(-360.0).unwrap(), 0.0);
    assert_eq!(normalize_lon_deg(540.0).unwrap(), 180.0);
    assert_eq!(normalize_lon_deg(-540.0).unwrap(), 180.0);
    assert_eq!(normalize_lon_deg(181.0).unwrap(), -179.0);
    assert_eq!(normalize_lon_deg(-181.0).unwrap(), 179.0);

    assert_eq!(normalize_bearing_deg(0.0).unwrap(), 0.0);
    assert_eq!(normalize_bearing_deg(360.0).unwrap(), 0.0);
    assert_eq!(normalize_bearing_deg(-90.0).unwrap(), 270.0);
    assert_eq!(normalize_bearing_deg(725.5).unwrap(), 5.5);
    assert_eq!(normalize_bearing_deg(-1e-16).unwrap(), 0.0);

    assert_eq!(
        LatLon::new(90.0, -180.0).unwrap(),
        LatLon {
            lat_deg: 90.0,
            lon_deg: 180.0
        }
    );
    assert_eq!(
        LatLon::new(-90.0, 540.0).unwrap(),
        LatLon {
            lat_deg: -90.0,
            lon_deg: 180.0
        }
    );

    assert_eq!(
        LatLon::new(90.0001, 0.0),
        Err(GreatCircleError::LatitudeOutOfRange)
    );
    assert_eq!(
        LatLon::new(-90.0001, 0.0),
        Err(GreatCircleError::LatitudeOutOfRange)
    );
    assert_eq!(LatLon::new(f64::NAN, 0.0), Err(GreatCircleError::NonFinite));
    assert_eq!(LatLon::new(0.0, f64::NAN), Err(GreatCircleError::NonFinite));
    assert_eq!(
        LatLon::new(f64::INFINITY, 0.0),
        Err(GreatCircleError::NonFinite)
    );
    assert_eq!(
        LatLon::new(0.0, f64::NEG_INFINITY),
        Err(GreatCircleError::NonFinite)
    );
}

#[test]
fn validation_rejections_sphere_and_scalars() {
    let earth = Sphere::default();
    let a = ll(0.0, 0.0);
    let b = ll(10.0, 10.0);

    assert_eq!(Sphere::new(0.0), Err(GreatCircleError::InvalidRadius));
    assert_eq!(Sphere::new(-1.0), Err(GreatCircleError::InvalidRadius));
    assert_eq!(Sphere::new(f64::NAN), Err(GreatCircleError::NonFinite));
    assert_eq!(Sphere::new(f64::INFINITY), Err(GreatCircleError::NonFinite));

    // Direct struct literals with invalid fields must also fail closed everywhere.
    let bad_sphere = Sphere { radius_m: -50.0 };
    let bad_lat = LatLon {
        lat_deg: 95.0,
        lon_deg: 0.0,
    };
    let nan_ll = LatLon {
        lat_deg: f64::NAN,
        lon_deg: 0.0,
    };

    assert_eq!(
        haversine_distance(a, b, bad_sphere),
        Err(GreatCircleError::InvalidRadius)
    );
    assert_eq!(
        haversine_distance(bad_lat, b, earth),
        Err(GreatCircleError::LatitudeOutOfRange)
    );
    assert_eq!(
        central_angle_rad(nan_ll, b),
        Err(GreatCircleError::NonFinite)
    );
    assert_eq!(
        destination(a, 90.0, 100.0, bad_sphere),
        Err(GreatCircleError::InvalidRadius)
    );
    assert_eq!(
        destination(a, f64::NAN, 100.0, earth),
        Err(GreatCircleError::NonFinite)
    );
    assert_eq!(
        destination(a, 90.0, f64::INFINITY, earth),
        Err(GreatCircleError::NonFinite)
    );

    // Intermediate fraction validation
    assert_eq!(
        intermediate(a, b, -0.01),
        Err(GreatCircleError::FractionOutOfRange)
    );
    assert_eq!(
        intermediate(a, b, 1.01),
        Err(GreatCircleError::FractionOutOfRange)
    );
    assert_eq!(
        intermediate(a, b, f64::NAN),
        Err(GreatCircleError::NonFinite)
    );
    assert_eq!(
        intermediate(a, b, f64::INFINITY),
        Err(GreatCircleError::NonFinite)
    );

    // Densify segment length validation & DoS cap
    assert_eq!(
        densify(a, b, 0.0, earth),
        Err(GreatCircleError::InvalidSegmentLength)
    );
    assert_eq!(
        densify(a, b, -10.0, earth),
        Err(GreatCircleError::InvalidSegmentLength)
    );
    assert_eq!(
        densify(a, b, f64::NAN, earth),
        Err(GreatCircleError::NonFinite)
    );
    assert_eq!(
        densify(a, b, f64::INFINITY, earth),
        Err(GreatCircleError::NonFinite)
    );

    let total = haversine_distance(a, b, earth).unwrap();
    let too_small = total / ((MAX_DENSIFY_SEGMENTS as f64) + 10.0);
    assert_eq!(
        densify(a, b, too_small, earth),
        Err(GreatCircleError::TooManySegments)
    );
}

#[test]
fn validation_rejections_coincident_antipodal_and_track_pole() {
    let earth = Sphere::default();
    let a = ll(35.6762, 139.6503);
    let anti = ll(-35.6762, -40.3497);
    let p = ll(10.0, 20.0);

    // Coincident rejects directional operations.
    assert_eq!(
        initial_bearing(a, a),
        Err(GreatCircleError::CoincidentPoints)
    );
    assert_eq!(final_bearing(a, a), Err(GreatCircleError::CoincidentPoints));
    assert_eq!(
        cross_track_distance(p, a, a, earth),
        Err(GreatCircleError::CoincidentPoints)
    );
    assert_eq!(
        along_track_distance(p, a, a, earth),
        Err(GreatCircleError::CoincidentPoints)
    );

    // Antipodal rejects all path/bearing operations (even f=0 and f=1 for intermediate).
    for (x, y) in [
        (a, anti),
        (ll(0.0, 0.0), ll(0.0, 180.0)),
        (ll(90.0, 0.0), ll(-90.0, 0.0)),
    ] {
        assert_eq!(
            initial_bearing(x, y),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(final_bearing(x, y), Err(GreatCircleError::AntipodalPoints));
        assert_eq!(
            intermediate(x, y, 0.0),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(
            intermediate(x, y, 0.5),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(
            intermediate(x, y, 1.0),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(midpoint(x, y), Err(GreatCircleError::AntipodalPoints));
        assert_eq!(
            cross_track_distance(p, x, y, earth),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(
            along_track_distance(p, x, y, earth),
            Err(GreatCircleError::AntipodalPoints)
        );
        assert_eq!(
            densify(x, y, 100_000.0, earth),
            Err(GreatCircleError::AntipodalPoints)
        );
    }

    // North Pole is equidistant from every point on the equator: cross-track is -pi*R/2,
    // while along-track projection is undefined.
    let eq_a = ll(0.0, 0.0);
    let eq_b = ll(0.0, 90.0);
    let np = ll(90.0, 0.0);
    assert_close_m(
        cross_track_distance(np, eq_a, eq_b, earth).unwrap(),
        -0.5 * PI * earth.radius_m,
        1e-5,
        "NP cross-track to eastbound equator",
    );
    assert_eq!(
        along_track_distance(np, eq_a, eq_b, earth),
        Err(GreatCircleError::UndefinedAlongTrack)
    );
}

#[test]
fn custom_sphere_radius_scaling_and_default() {
    let default_sphere = Sphere::default();
    assert_eq!(default_sphere.radius_m, MEAN_EARTH_RADIUS_M);
    assert_eq!(default_sphere.radius_m, 6_371_008.8);

    let custom = Sphere::new(1_000_000.0).unwrap();
    let ratio = default_sphere.radius_m / custom.radius_m;

    let a = ll(12.0, 34.0);
    let b = ll(-20.0, 78.0);
    let p = ll(5.0, 50.0);

    let d_earth = haversine_distance(a, b, default_sphere).unwrap();
    let d_custom = haversine_distance(a, b, custom).unwrap();
    assert_close_m(
        d_earth,
        d_custom * ratio,
        1e-5,
        "distance scales with radius",
    );

    let xt_earth = cross_track_distance(p, a, b, default_sphere).unwrap();
    let xt_custom = cross_track_distance(p, a, b, custom).unwrap();
    assert_close_m(
        xt_earth,
        xt_custom * ratio,
        1e-5,
        "cross-track scales with radius",
    );

    let at_earth = along_track_distance(p, a, b, default_sphere).unwrap();
    let at_custom = along_track_distance(p, a, b, custom).unwrap();
    assert_close_m(
        at_earth,
        at_custom * ratio,
        1e-5,
        "along-track scales with radius",
    );
}

#[test]
fn sphere_methods_match_free_functions() {
    let s = Sphere::default();
    let a = ll(37.7749, -122.4194);
    let b = ll(40.7128, -74.0060);
    let p = ll(41.8781, -87.6298);

    assert_eq!(s.distance(a, b), haversine_distance(a, b, s));
    assert_eq!(
        s.destination(a, 75.0, 500_000.0),
        destination(a, 75.0, 500_000.0, s)
    );
    assert_eq!(
        s.cross_track_distance(p, a, b),
        cross_track_distance(p, a, b, s)
    );
    assert_eq!(
        s.along_track_distance(p, a, b),
        along_track_distance(p, a, b, s)
    );
    assert_eq!(s.densify(a, b, 250_000.0), densify(a, b, 250_000.0, s));
}

#[test]
fn small_distance_numerical_stability() {
    let earth = Sphere::default();
    let a = ll(47.6062, -122.3321);

    for step_m in [1.0, 0.01] {
        let b = destination(a, 53.0, step_m, earth).unwrap();
        let d = haversine_distance(a, b, earth).unwrap();
        assert_close_m(d, step_m, 1e-7, &format!("small distance {step_m} m"));

        let brg = initial_bearing(a, b).unwrap();
        assert_close_deg(brg, 53.0, 1e-4, &format!("small bearing {step_m} m"));

        let mid = intermediate(a, b, 0.5).unwrap();
        assert_close_m(
            haversine_distance(a, mid, earth).unwrap(),
            0.5 * step_m,
            1e-7,
            "small intermediate nlerp",
        );
    }
}

#[test]
fn error_display_and_std_error() {
    let variants: [GreatCircleError; 9] = [
        GreatCircleError::NonFinite,
        GreatCircleError::LatitudeOutOfRange,
        GreatCircleError::InvalidRadius,
        GreatCircleError::InvalidSegmentLength,
        GreatCircleError::FractionOutOfRange,
        GreatCircleError::CoincidentPoints,
        GreatCircleError::AntipodalPoints,
        GreatCircleError::UndefinedAlongTrack,
        GreatCircleError::TooManySegments,
    ];

    for err in variants {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        let dyn_err: &dyn std::error::Error = &err;
        assert_eq!(dyn_err.to_string(), msg);
    }
}
