use std::f64::consts::TAU;

use gis_core::{
    SimplifyError, douglas_peucker, simplify_ring, visvalingam_to_count, visvalingam_whyatt,
};

fn assert_strictly_increasing(indices: &[usize], len: usize) {
    assert!(!indices.is_empty());
    assert_eq!(indices[0], 0);
    assert_eq!(*indices.last().unwrap(), len - 1);
    for w in indices.windows(2) {
        assert!(
            w[0] < w[1],
            "expected strictly increasing indices, got {} then {}",
            w[0],
            w[1]
        );
    }
}

fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq == 0.0 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * abx)).hypot(p[1] - (a[1] + t * aby))
}

fn assert_rdp_error_bound(points: &[[f64; 2]], kept: &[usize], tolerance: f64) {
    for pair in kept.windows(2) {
        let a = points[pair[0]];
        let b = points[pair[1]];
        for (i, &p) in points.iter().enumerate().take(pair[1]).skip(pair[0] + 1) {
            let d = seg_dist(p, a, b);
            assert!(
                d <= tolerance + 1e-12,
                "omitted point {i} exceeded tolerance: {d} > {tolerance}"
            );
        }
    }
}

#[test]
fn douglas_peucker_collinear_reduces_to_endpoints() {
    let horizontal: Vec<[f64; 2]> = (0..25).map(|i| [i as f64, 3.0]).collect();
    assert_eq!(douglas_peucker(&horizontal, 1e-9).unwrap(), vec![0, 24]);

    let diagonal: Vec<[f64; 2]> = (0..15)
        .map(|i| [i as f64 * 2.0, i as f64 * 3.0 + 1.0])
        .collect();
    assert_eq!(douglas_peucker(&diagonal, 1e-9).unwrap(), vec![0, 14]);

    let vertical: Vec<[f64; 2]> = (0..10).map(|i| [-5.0, i as f64 * 0.5]).collect();
    assert_eq!(douglas_peucker(&vertical, 1e-6).unwrap(), vec![0, 9]);
}

#[test]
fn douglas_peucker_zigzag_kept_above_tolerance_and_collapsed_below() {
    let zigzag = [
        [0.0, 0.0],
        [1.0, 2.0],
        [2.0, 0.0],
        [3.0, 2.0],
        [4.0, 0.0],
        [5.0, 2.0],
        [6.0, 0.0],
    ];
    // Amplitude is 2.0: tolerance below 2.0 preserves all peaks and troughs.
    let kept = douglas_peucker(&zigzag, 0.5).unwrap();
    assert_eq!(kept, vec![0, 1, 2, 3, 4, 5, 6]);

    // Tolerance at or above amplitude collapses interior zigzag to endpoints.
    let collapsed = douglas_peucker(&zigzag, 2.5).unwrap();
    assert_eq!(collapsed, vec![0, 6]);
}

#[test]
fn douglas_peucker_tolerance_zero_keeps_everything() {
    let points = [
        [0.0, 0.0],
        [1.0, 0.0],
        [2.0, 0.0],
        [2.0, 0.0],
        [3.0, 1.0],
        [4.0, 2.0],
        [5.0, 3.0],
    ];
    let kept = douglas_peucker(&points, 0.0).unwrap();
    assert_eq!(kept, vec![0, 1, 2, 3, 4, 5, 6]);
}

#[test]
fn douglas_peucker_two_points_returns_both() {
    let pts = [[1.0, 2.0], [5.0, 8.0]];
    assert_eq!(douglas_peucker(&pts, 0.0).unwrap(), vec![0, 1]);
    assert_eq!(douglas_peucker(&pts, 100.0).unwrap(), vec![0, 1]);
}

#[test]
fn douglas_peucker_hundred_thousand_points_no_recursion() {
    // Run on a 256 KB thread stack (well below Windows' 1 MB main-thread stack)
    // to prove the implementation is strictly iterative.
    let handle = std::thread::Builder::new()
        .name("dp-100k-small-stack".into())
        .stack_size(256 * 1024)
        .spawn(|| {
            let n = 100_000;
            let wave: Vec<[f64; 2]> = (0..n)
                .map(|i| {
                    let x = i as f64 * 0.001;
                    let y = (x * 0.25).sin() * 5.0 + (x * 1.5).cos() * 0.5;
                    [x, y]
                })
                .collect();

            let tol = 0.05;
            let kept = douglas_peucker(&wave, tol).unwrap();
            assert_strictly_increasing(&kept, n);
            assert!(
                kept.len() < n / 20,
                "expected substantial simplification, got {}",
                kept.len()
            );
            assert_rdp_error_bound(&wave, &kept, tol);

            // Also verify 100k collinear points reduce cleanly to endpoints.
            let line: Vec<[f64; 2]> = (0..n).map(|i| [i as f64, i as f64 * 0.5]).collect();
            assert_eq!(douglas_peucker(&line, 1e-6).unwrap(), vec![0, n - 1]);
        })
        .expect("spawn thread");
    handle
        .join()
        .expect("100k douglas_peucker should not overflow stack");
}

#[test]
fn douglas_peucker_hairpin_foldback_preserved() {
    let foldback = [[0.0, 0.0], [10.0, 0.0], [1.0, 0.0]];
    // Distance from (10, 0) to segment (0, 0)-(1, 0) is 9.0, so it must be kept.
    assert_eq!(douglas_peucker(&foldback, 1.0).unwrap(), vec![0, 1, 2]);
    assert_eq!(douglas_peucker(&foldback, 9.5).unwrap(), vec![0, 2]);
}

#[test]
fn douglas_peucker_strictly_increasing_and_error_bound() {
    let pts: Vec<[f64; 2]> = (0..300)
        .map(|i| {
            let t = i as f64 * 0.05;
            [t * t.cos(), t * t.sin()]
        })
        .collect();
    for &tol in &[0.01, 0.1, 0.5, 2.0] {
        let kept = douglas_peucker(&pts, tol).unwrap();
        assert_strictly_increasing(&kept, pts.len());
        assert_rdp_error_bound(&pts, &kept, tol);
    }
}

#[test]
fn douglas_peucker_monotonic_vertex_count_with_tolerance() {
    let pts: Vec<[f64; 2]> = (0..500)
        .map(|i| {
            let x = i as f64 * 0.1;
            [x, (x * 0.3).sin() * 4.0 + (x * 1.7).sin() * 0.6]
        })
        .collect();
    let c0 = douglas_peucker(&pts, 0.0).unwrap().len();
    let c1 = douglas_peucker(&pts, 0.05).unwrap().len();
    let c2 = douglas_peucker(&pts, 0.5).unwrap().len();
    let c3 = douglas_peucker(&pts, 5.0).unwrap().len();
    assert_eq!(c0, pts.len());
    assert!(c0 >= c1 && c1 >= c2 && c2 >= c3 && c3 >= 2);
}

#[test]
fn visvalingam_whyatt_collinear_reduces_to_endpoints() {
    let pts: Vec<[f64; 2]> = (0..20).map(|i| [i as f64, 2.0 * i as f64 - 3.0]).collect();
    assert_eq!(visvalingam_whyatt(&pts, 1e-12).unwrap(), vec![0, 19]);
}

#[test]
fn visvalingam_whyatt_zero_min_area_keeps_everything() {
    let pts = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 1.0], [4.0, 0.0]];
    assert_eq!(visvalingam_whyatt(&pts, 0.0).unwrap(), vec![0, 1, 2, 3, 4]);
}

#[test]
fn visvalingam_whyatt_zigzag_threshold() {
    // Each peak triangle has base 2 and height 2 -> area = 2.0.
    let zigzag = [[0.0, 0.0], [1.0, 2.0], [2.0, 0.0], [3.0, 2.0], [4.0, 0.0]];
    // Below area 2.0, every vertex is retained.
    assert_eq!(
        visvalingam_whyatt(&zigzag, 1.5).unwrap(),
        vec![0, 1, 2, 3, 4]
    );
    // At exact area 2.0, vertices with area >= min_area are retained.
    assert_eq!(
        visvalingam_whyatt(&zigzag, 2.0).unwrap(),
        vec![0, 1, 2, 3, 4]
    );
    // Above all resulting effective areas, collapses to endpoints.
    assert_eq!(visvalingam_whyatt(&zigzag, 10.0).unwrap(), vec![0, 4]);
}

#[test]
fn visvalingam_whyatt_selective_bump_removal() {
    // Index 1 forms a tiny triangle (area = 0.1), index 3 forms a large peak (area = 2.0).
    let pts = [[0.0, 0.0], [1.0, 0.1], [2.0, 0.0], [3.0, 2.0], [4.0, 0.0]];
    assert_eq!(visvalingam_whyatt(&pts, 0.5).unwrap(), vec![0, 2, 3, 4]);
    assert_eq!(visvalingam_whyatt(&pts, 3.0).unwrap(), vec![0, 3, 4]);
    assert_eq!(visvalingam_whyatt(&pts, 5.0).unwrap(), vec![0, 4]);
}

#[test]
fn visvalingam_whyatt_effective_area_clamping() {
    // Removing a vertex can temporarily shrink a neighbor's raw triangle area below the
    // previously removed area; effective-area clamping keeps the sequence monotonic.
    let pts = [[0.0, 0.0], [2.0, 0.0], [2.0, 1.0], [4.0, 0.2], [6.0, 0.0]];
    // Initial areas:
    // idx 1: (0,0)-(2,0)-(2,1) -> 1.0
    // idx 2: (2,0)-(2,1)-(4,0.2) -> 1.0
    // idx 3: (2,1)-(4,0.2)-(6,0) -> 0.5 * |(2,-0.8)x(4,-1.0)| = 0.5 * |-2.0 + 3.2| = 0.6
    // First removed: idx 3 (area 0.6).
    // Neighbor idx 2 becomes (2,0)-(2,1)-(6,0) -> area 2.0.
    // Next removed: idx 1 (area 1.0).
    // Neighbor idx 2 becomes (0,0)-(2,1)-(6,0) -> area 3.0.
    assert_eq!(visvalingam_whyatt(&pts, 0.7).unwrap(), vec![0, 1, 2, 4]);
    assert_eq!(visvalingam_whyatt(&pts, 1.5).unwrap(), vec![0, 2, 4]);
    assert_eq!(visvalingam_whyatt(&pts, 3.5).unwrap(), vec![0, 4]);
}

#[test]
fn visvalingam_whyatt_large_coordinates_no_overflow_drop() {
    // Direct cross product overflows to inf - inf = NaN; scaled area is ~5e399 (+inf),
    // so the middle vertex must be retained for every finite min_area threshold.
    let pts = [[0.0, 0.0], [1e200, 1e200], [1e200, 2e200]];
    assert_eq!(visvalingam_whyatt(&pts, 1.0).unwrap(), vec![0, 1, 2]);
    assert_eq!(visvalingam_whyatt(&pts, f64::MAX).unwrap(), vec![0, 1, 2]);

    // Collinear extreme coordinates still have zero area and collapse to endpoints.
    let collinear = [[0.0, 0.0], [1e200, 1e200], [2e200, 2e200]];
    assert_eq!(visvalingam_whyatt(&collinear, 1.0).unwrap(), vec![0, 2]);

    // Coordinates spanning ±1e308 where raw differences b - a themselves overflow.
    let extreme_span = [[-1e308, 0.0], [1e308, 1e308], [1e308, -1e308]];
    assert_eq!(
        visvalingam_whyatt(&extreme_span, f64::MAX).unwrap(),
        vec![0, 1, 2]
    );
    assert_eq!(visvalingam_to_count(&extreme_span, 2).unwrap(), vec![0, 2]);
}

#[test]
fn visvalingam_whyatt_hundred_thousand_points() {
    let n = 100_000;
    let pts: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let x = i as f64 * 0.01;
            [x, (x * 0.1).sin() * 10.0]
        })
        .collect();
    let kept = visvalingam_whyatt(&pts, 0.01).unwrap();
    assert_strictly_increasing(&kept, n);
    assert!(kept.len() < n / 5);
}

#[test]
fn visvalingam_to_count_exact_target_across_range() {
    let pts: Vec<[f64; 2]> = (0..50)
        .map(|i| {
            let x = i as f64 * 0.2;
            [x, (x * 0.7).sin() * 3.0 + (x * 1.9).cos() * 0.8]
        })
        .collect();

    for target in 2..=pts.len() {
        let kept = visvalingam_to_count(&pts, target).unwrap();
        assert_eq!(kept.len(), target, "expected exact target count {target}");
        assert_strictly_increasing(&kept, pts.len());
    }
}

#[test]
fn visvalingam_to_count_target_above_len_keeps_all() {
    let pts = [[0.0, 0.0], [1.0, 1.0], [2.0, 0.0], [3.0, 1.0]];
    assert_eq!(visvalingam_to_count(&pts, 4).unwrap(), vec![0, 1, 2, 3]);
    assert_eq!(visvalingam_to_count(&pts, 100).unwrap(), vec![0, 1, 2, 3]);
}

#[test]
fn visvalingam_to_count_deterministic_area_index_tie_break() {
    // Symmetric twin peaks: indices 1, 2, 3 all have exact initial triangle area 1.0.
    // Tie-breaking by (area, index) must eliminate index 1 first.
    let pts = [[0.0, 0.0], [1.0, 1.0], [2.0, 0.0], [3.0, 1.0], [4.0, 0.0]];
    let kept_4 = visvalingam_to_count(&pts, 4).unwrap();
    assert_eq!(kept_4, vec![0, 2, 3, 4]);

    // After removing 1, index 2 has area (0,0)-(2,0)-(3,1) = 1.0 and index 3 has area (2,0)-(3,1)-(4,0) = 1.0.
    // Tie-breaking by (area, index) eliminates index 2 before index 3.
    let kept_3 = visvalingam_to_count(&pts, 3).unwrap();
    assert_eq!(kept_3, vec![0, 3, 4]);

    let kept_2 = visvalingam_to_count(&pts, 2).unwrap();
    assert_eq!(kept_2, vec![0, 4]);
}

#[test]
fn visvalingam_to_count_preserves_dominant_peak() {
    // Triangular mountain rising from (0, 0) to peak (10, 25) and falling to (20, 0),
    // with small noise along both slopes. Every slope vertex has small triangle area,
    // so simplifying to 3 vertices retains [0, 10, 20].
    let pts: Vec<[f64; 2]> = (0..=20)
        .map(|i| {
            let x = i as f64;
            let base_y = if i <= 10 {
                i as f64 * 2.5
            } else {
                (20 - i) as f64 * 2.5
            };
            let jitter = if i == 0 || i == 10 || i == 20 {
                0.0
            } else if i % 2 == 1 {
                0.05
            } else {
                -0.05
            };
            [x, base_y + jitter]
        })
        .collect();

    let kept = visvalingam_to_count(&pts, 3).unwrap();
    assert_eq!(kept, vec![0, 10, 20]);
}

#[test]
fn visvalingam_to_count_two_points() {
    let pts = [[0.0, 0.0], [5.0, 5.0]];
    assert_eq!(visvalingam_to_count(&pts, 2).unwrap(), vec![0, 1]);
    assert_eq!(visvalingam_to_count(&pts, 10).unwrap(), vec![0, 1]);
}

#[test]
fn simplify_ring_subdivided_square_reduces_to_corners_and_preserves_closure() {
    let ring = [
        [0.0, 0.0],
        [0.5, 0.0],
        [1.0, 0.0],
        [1.0, 0.5],
        [1.0, 1.0],
        [0.5, 1.0],
        [0.0, 1.0],
        [0.0, 0.5],
        [0.0, 0.0],
    ];
    let kept = simplify_ring(&ring, 1e-6).unwrap();
    assert_eq!(kept, vec![0, 2, 4, 6, 8]);
    assert_strictly_increasing(&kept, ring.len());
    assert_eq!(ring[kept[0]], ring[*kept.last().unwrap()]);
}

#[test]
fn simplify_ring_keeps_at_least_four_points_under_huge_tolerance() {
    let n = 64;
    let mut ring: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let theta = TAU * (i as f64) / (n as f64);
            [theta.cos(), theta.sin()]
        })
        .collect();
    ring.push(ring[0]);

    let kept = simplify_ring(&ring, 1_000.0).unwrap();
    assert!(
        kept.len() >= 4,
        "ring must retain at least 4 points, got {}",
        kept.len()
    );
    assert_eq!(kept.len(), 4);
    assert_strictly_increasing(&kept, ring.len());
    assert_eq!(ring[kept[0]], ring[*kept.last().unwrap()]);
}

#[test]
fn simplify_ring_restores_fourth_point_when_rdp_returns_three() {
    // Circle of radius 1 (diameter 2): tolerance 1.5 lets RDP keep [0, opposite, end] (3 pts).
    // simplify_ring must add a 4th vertex so the ring stays a valid polygon ring.
    let n = 36;
    let mut ring: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let theta = TAU * (i as f64) / (n as f64);
            [theta.cos(), theta.sin()]
        })
        .collect();
    ring.push(ring[0]);

    let kept = simplify_ring(&ring, 1.5).unwrap();
    assert_eq!(kept.len(), 4);
    assert_strictly_increasing(&kept, ring.len());
    assert_eq!(ring[kept[0]], ring[*kept.last().unwrap()]);
}

#[test]
fn simplify_ring_four_point_triangle_unchanged() {
    let tri = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];
    assert_eq!(simplify_ring(&tri, 0.0).unwrap(), vec![0, 1, 2, 3]);
    assert_eq!(simplify_ring(&tri, 100.0).unwrap(), vec![0, 1, 2, 3]);
}

#[test]
fn simplify_ring_tolerance_zero_keeps_everything() {
    let ring = [
        [0.0, 0.0],
        [0.5, 0.0],
        [1.0, 0.0],
        [1.0, 1.0],
        [0.0, 1.0],
        [0.0, 0.0],
    ];
    assert_eq!(simplify_ring(&ring, 0.0).unwrap(), vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn simplify_ring_circle_preserves_closure_and_error_bound() {
    let n = 200;
    let mut ring: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let theta = TAU * (i as f64) / (n as f64);
            [10.0 * theta.cos(), 10.0 * theta.sin()]
        })
        .collect();
    ring.push(ring[0]);

    let tol = 0.2;
    let kept = simplify_ring(&ring, tol).unwrap();
    assert!(kept.len() >= 4);
    assert!(kept.len() < ring.len() / 4);
    assert_strictly_increasing(&kept, ring.len());
    assert_eq!(ring[kept[0]], ring[*kept.last().unwrap()]);
    assert_rdp_error_bound(&ring, &kept, tol);
}

#[test]
fn errors_too_few_points() {
    let empty: &[[f64; 2]] = &[];
    let one = [[0.0, 0.0]];
    let two = [[0.0, 0.0], [1.0, 0.0]];
    let three = [[0.0, 0.0], [1.0, 0.0], [0.0, 0.0]];

    assert_eq!(
        douglas_peucker(empty, 1.0),
        Err(SimplifyError::TooFewPoints(0))
    );
    assert_eq!(
        douglas_peucker(&one, 1.0),
        Err(SimplifyError::TooFewPoints(1))
    );

    assert_eq!(
        visvalingam_whyatt(empty, 1.0),
        Err(SimplifyError::TooFewPoints(0))
    );
    assert_eq!(
        visvalingam_whyatt(&one, 1.0),
        Err(SimplifyError::TooFewPoints(1))
    );

    assert_eq!(
        visvalingam_to_count(empty, 2),
        Err(SimplifyError::TooFewPoints(0))
    );
    assert_eq!(
        visvalingam_to_count(&one, 2),
        Err(SimplifyError::TooFewPoints(1))
    );

    assert_eq!(
        simplify_ring(empty, 1.0),
        Err(SimplifyError::TooFewPoints(0))
    );
    assert_eq!(
        simplify_ring(&one, 1.0),
        Err(SimplifyError::TooFewPoints(1))
    );
    assert_eq!(
        simplify_ring(&two, 1.0),
        Err(SimplifyError::TooFewPoints(2))
    );
    assert_eq!(
        simplify_ring(&three, 1.0),
        Err(SimplifyError::TooFewPoints(3))
    );
}

#[test]
fn errors_non_finite_coordinates() {
    let nan_x = [[0.0, 0.0], [f64::NAN, 1.0], [2.0, 0.0], [0.0, 0.0]];
    let inf_y = [[0.0, 0.0], [1.0, 0.0], [2.0, f64::INFINITY], [0.0, 0.0]];
    let neg_inf = [[0.0, 0.0], [1.0, 0.0], [2.0, 1.0], [f64::NEG_INFINITY, 0.0]];

    assert_eq!(
        douglas_peucker(&nan_x, 0.1),
        Err(SimplifyError::NonFinite(1))
    );
    assert_eq!(
        visvalingam_whyatt(&inf_y, 0.1),
        Err(SimplifyError::NonFinite(2))
    );
    assert_eq!(
        visvalingam_to_count(&neg_inf, 2),
        Err(SimplifyError::NonFinite(3))
    );
    assert_eq!(simplify_ring(&inf_y, 0.1), Err(SimplifyError::NonFinite(2)));
}

#[test]
fn errors_bad_tolerance() {
    let pts = [[0.0, 0.0], [1.0, 1.0], [2.0, 0.0], [0.0, 0.0]];

    assert_eq!(
        douglas_peucker(&pts, -0.1),
        Err(SimplifyError::BadTolerance(-0.1))
    );
    assert!(matches!(
        douglas_peucker(&pts, f64::NAN),
        Err(SimplifyError::BadTolerance(v)) if v.is_nan()
    ));
    assert_eq!(
        douglas_peucker(&pts, f64::INFINITY),
        Err(SimplifyError::BadTolerance(f64::INFINITY))
    );
    assert_eq!(
        douglas_peucker(&pts, f64::NEG_INFINITY),
        Err(SimplifyError::BadTolerance(f64::NEG_INFINITY))
    );

    assert_eq!(
        visvalingam_whyatt(&pts, -1.0),
        Err(SimplifyError::BadTolerance(-1.0))
    );
    assert!(matches!(
        visvalingam_whyatt(&pts, f64::NAN),
        Err(SimplifyError::BadTolerance(v)) if v.is_nan()
    ));
    assert_eq!(
        visvalingam_whyatt(&pts, f64::INFINITY),
        Err(SimplifyError::BadTolerance(f64::INFINITY))
    );

    assert_eq!(
        simplify_ring(&pts, -1e-9),
        Err(SimplifyError::BadTolerance(-1e-9))
    );
    assert!(matches!(
        simplify_ring(&pts, f64::NAN),
        Err(SimplifyError::BadTolerance(v)) if v.is_nan()
    ));
    assert_eq!(
        simplify_ring(&pts, f64::INFINITY),
        Err(SimplifyError::BadTolerance(f64::INFINITY))
    );
}

#[test]
fn errors_bad_target() {
    let pts = [[0.0, 0.0], [1.0, 1.0], [2.0, 0.0]];
    assert_eq!(
        visvalingam_to_count(&pts, 0),
        Err(SimplifyError::BadTarget(0))
    );
    assert_eq!(
        visvalingam_to_count(&pts, 1),
        Err(SimplifyError::BadTarget(1))
    );
}

#[test]
fn simplify_error_display_and_std_error() {
    let errs: Vec<Box<dyn std::error::Error>> = vec![
        Box::new(SimplifyError::TooFewPoints(1)),
        Box::new(SimplifyError::NonFinite(4)),
        Box::new(SimplifyError::BadTolerance(-0.5)),
        Box::new(SimplifyError::BadTarget(1)),
    ];
    for err in errs {
        let msg = err.to_string();
        assert!(!msg.is_empty());
    }
}
