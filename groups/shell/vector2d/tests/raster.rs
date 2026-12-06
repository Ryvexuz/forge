use vector2d::geom::{Point, Polyline};
use vector2d::path::FillRule;
use vector2d::raster::fill;

fn rect_poly(x0: f32, y0: f32, x1: f32, y1: f32) -> Polyline {
    Polyline::new(
        vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ],
        true,
    )
}

#[test]
fn fill_known_coverage_and_rules() {
    // Half-pixel axis-aligned rectangle covering left half of pixel (2, 2): [2.0, 2.5] x [2.0, 3.0].
    let half = fill(&[rect_poly(2.0, 2.0, 2.5, 3.0)], FillRule::NonZero, 8, 8);
    assert!((half.get(2, 2) - 0.5).abs() <= 1.0 / 255.0);
    assert!((half.get(3, 2) - 0.0).abs() <= 1e-6);

    // 1x1 square whose corners are the centers of four pixels: [1.5, 2.5] x [1.5, 2.5] -> 0.25 each.
    let four = fill(&[rect_poly(1.5, 1.5, 2.5, 2.5)], FillRule::NonZero, 8, 8);
    for (x, y) in [(1, 1), (2, 1), (1, 2), (2, 2)] {
        assert!(
            (four.get(x, y) - 0.25).abs() <= 1.0 / 255.0,
            "pixel ({x},{y}) got {}",
            four.get(x, y)
        );
    }

    // 1x1 square exactly covering pixel (3, 3): 1.0 inside, 0.0 in neighbors.
    let exact = fill(&[rect_poly(3.0, 3.0, 4.0, 4.0)], FillRule::NonZero, 8, 8);
    assert!((exact.get(3, 3) - 1.0).abs() <= 1e-6);
    assert!((exact.get(2, 3) - 0.0).abs() <= 1e-6);
    assert!((exact.get(4, 3) - 0.0).abs() <= 1e-6);
    assert!((exact.get(3, 2) - 0.0).abs() <= 1e-6);
    assert!((exact.get(3, 4) - 0.0).abs() <= 1e-6);

    // Five-point star: filled center under NonZero, hole in center under EvenOdd.
    let mut star_pts = Vec::new();
    let cx = 32.0_f32;
    let cy = 32.0_f32;
    let r = 24.0_f32;
    for k in 0..5 {
        let idx = (k * 2) % 5;
        let angle = -std::f32::consts::FRAC_PI_2 + (idx as f32) * std::f32::consts::TAU / 5.0;
        star_pts.push(Point::new(cx + r * angle.cos(), cy + r * angle.sin()));
    }
    let star = [Polyline::new(star_pts, true)];
    let star_nz = fill(&star, FillRule::NonZero, 64, 64);
    let star_eo = fill(&star, FillRule::EvenOdd, 64, 64);
    assert!((star_nz.get(32, 32) - 1.0).abs() <= 1e-5);
    assert!((star_eo.get(32, 32) - 0.0).abs() <= 1e-5);

    // Empty and zero-area paths give zero coverage without panic.
    let empty = fill(&[], FillRule::NonZero, 16, 16);
    assert!(empty.coverage.iter().all(|&c| c == 0.0));
    let zero_area = fill(&[rect_poly(4.0, 4.0, 4.0, 10.0)], FillRule::NonZero, 16, 16);
    assert!(zero_area.coverage.iter().all(|&c| c == 0.0));

    // Large off-canvas polygon covering > 10 million pixels outside canvas finishes fast and stays bounded.
    let t0 = std::time::Instant::now();
    let huge = fill(&[rect_poly(-5000.0, -5000.0, 5000.0, 5000.0)], FillRule::NonZero, 32, 32);
    assert!(t0.elapsed().as_millis() < 200);
    assert!(huge.coverage.iter().all(|&c| (c - 1.0).abs() <= 1e-6));
}
