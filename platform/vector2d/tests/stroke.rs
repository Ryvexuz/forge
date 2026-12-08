use vector2d::geom::{Point, Polyline};
use vector2d::path::FillRule;
use vector2d::raster::fill;
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle, stroke};

fn supersampled_area(polys: &[Polyline], w: u32, h: u32, scale: u32) -> f64 {
    let scaled: Vec<Polyline> = polys
        .iter()
        .map(|p| {
            Polyline::new(
                p.points
                    .iter()
                    .map(|pt| Point::new(pt.x * (scale as f32), pt.y * (scale as f32)))
                    .collect(),
                p.closed,
            )
        })
        .collect();
    let mask = fill(&scaled, FillRule::NonZero, w * scale, h * scale);
    let sum: f64 = mask.coverage.iter().map(|&c| c as f64).sum();
    sum / ((scale as f64) * (scale as f64))
}

#[test]
fn stroke_area_joins_caps() {
    let w = 10.0_f32;
    let len = 40.0_f32;
    let line = [Polyline::new(
        vec![Point::new(20.0, 30.0), Point::new(20.0 + len, 30.0)],
        false,
    )];

    // Butt cap: area = w * L
    let butt = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_butt = supersampled_area(&butt, 100, 60, 8);
    let exp_butt = (w * len) as f64;
    assert!(
        ((area_butt - exp_butt).abs() / exp_butt) < 0.005,
        "butt area {area_butt} vs {exp_butt}"
    );

    // Square cap: area = w * L + w * w
    let square = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_sq = supersampled_area(&square, 100, 60, 8);
    let exp_sq = (w * len + w * w) as f64;
    assert!(
        ((area_sq - exp_sq).abs() / exp_sq) < 0.005,
        "square area {area_sq} vs {exp_sq}"
    );

    // Round cap: area = w * L + pi * w * w / 4
    let round = stroke(
        &line,
        StrokeStyle {
            width: w,
            cap: LineCap::Round,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_rd = supersampled_area(&round, 100, 60, 8);
    let exp_rd = (w * len) as f64 + std::f64::consts::PI * (w as f64) * (w as f64) / 4.0;
    assert!(
        ((area_rd - exp_rd).abs() / exp_rd) < 0.005,
        "round area {area_rd} vs {exp_rd}"
    );

    // Right-angle corner joins: L1 = 30, L2 = 30, w = 10 -> half_w = 5
    // Overlap square at corner has area r^2 = 25.
    // Miter: 2*w*L - r^2 + r^2 = 2*300 = 600
    // Bevel: 2*w*L - r^2 + 0.5*r^2 = 600 - 12.5 = 587.5
    // Round: 2*w*L - r^2 + (pi/4)*r^2 = 575 + 19.635 = 594.635
    let corner = [Polyline::new(
        vec![
            Point::new(20.0, 20.0),
            Point::new(50.0, 20.0),
            Point::new(50.0, 50.0),
        ],
        false,
    )];
    let miter_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_miter = supersampled_area(&miter_c, 80, 80, 8);
    assert!(((area_miter - 600.0).abs() / 600.0) < 0.005, "miter {area_miter}");

    let bevel_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Bevel,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_bevel = supersampled_area(&bevel_c, 80, 80, 8);
    assert!(((area_bevel - 587.5).abs() / 587.5) < 0.005, "bevel {area_bevel}");

    // Miter limit < sqrt(2) turns right-angle miter into bevel!
    let miter_limited = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 1.2,
        },
    )
    .unwrap();
    let area_limited = supersampled_area(&miter_limited, 80, 80, 8);
    assert!(
        ((area_limited - 587.5).abs() / 587.5) < 0.005,
        "miter_limit fallback {area_limited}"
    );

    let round_c = stroke(
        &corner,
        StrokeStyle {
            width: w,
            cap: LineCap::Butt,
            join: LineJoin::Round,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    let area_round_c = supersampled_area(&round_c, 80, 80, 8);
    let exp_round_c = 575.0 + std::f64::consts::FRAC_PI_4 * 25.0;
    assert!(
        ((area_round_c - exp_round_c).abs() / exp_round_c) < 0.005,
        "round join {area_round_c} vs {exp_round_c}"
    );

    // Zero-length segment: butt = empty, round = disk
    let pt = [Polyline::new(vec![Point::new(15.0, 15.0)], false)];
    assert!(
        stroke(
            &pt,
            StrokeStyle {
                width: 6.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
        )
        .unwrap()
        .is_empty()
    );
    let dot = stroke(
        &pt,
        StrokeStyle {
            width: 6.0,
            cap: LineCap::Round,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
    )
    .unwrap();
    assert!(!dot.is_empty());

    // Error cases: width <= 0, non-finite width/coords
    assert!(stroke(&line, StrokeStyle { width: 0.0, ..Default::default() }).is_err());
    assert!(stroke(&line, StrokeStyle { width: -2.0, ..Default::default() }).is_err());
    assert!(stroke(&line, StrokeStyle { width: f32::NAN, ..Default::default() }).is_err());
}
