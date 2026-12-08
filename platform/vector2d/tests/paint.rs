use vector2d::geom::{Matrix, Point};
use vector2d::paint::{Color, GradientStop, Paint, SpreadMode};

#[test]
fn gradient_known_values() {
    let stops_2 = vec![
        GradientStop {
            offset: 0.0,
            color: Color::new(1.0, 0.0, 0.0, 1.0),
        },
        GradientStop {
            offset: 1.0,
            color: Color::new(0.0, 0.0, 1.0, 1.0),
        },
    ];

    // Linear gradient from x=0 to x=10 (pixel centers at x + 0.5)
    // Pad: t=-0.5/10 -> 0 -> (1,0,0); t=5/10 -> (0.5,0,0.5); t=12.5/10 -> 1 -> (0,0,1)
    let lin_pad = Paint::LinearGradient {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        spread: SpreadMode::Pad,
        stops: stops_2.clone(),
        transform: Matrix::IDENTITY,
    };
    assert!((lin_pad.sample_at(Point::new(-2.0, 0.5)).r - 1.0).abs() < 1e-5);
    assert!((lin_pad.sample_at(Point::new(5.0, 0.5)).r - 0.5).abs() < 1e-5);
    assert!((lin_pad.sample_at(Point::new(5.0, 0.5)).b - 0.5).abs() < 1e-5);
    assert!((lin_pad.sample_at(Point::new(15.0, 0.5)).b - 1.0).abs() < 1e-5);

    // Reflect: t=1.2 -> 0.8 (r=0.2, b=0.8)
    let lin_reflect = Paint::LinearGradient {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        spread: SpreadMode::Reflect,
        stops: stops_2.clone(),
        transform: Matrix::IDENTITY,
    };
    let ref_c = lin_reflect.sample_at(Point::new(12.0, 0.5));
    assert!((ref_c.r - 0.2).abs() < 1e-5 && (ref_c.b - 0.8).abs() < 1e-5);

    // Repeat: t=1.2 -> 0.2 (r=0.8, b=0.2)
    let lin_repeat = Paint::LinearGradient {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        spread: SpreadMode::Repeat,
        stops: stops_2,
        transform: Matrix::IDENTITY,
    };
    let rep_c = lin_repeat.sample_at(Point::new(12.0, 0.5));
    assert!((rep_c.r - 0.8).abs() < 1e-5 && (rep_c.b - 0.2).abs() < 1e-5);

    // Radial gradient with 3 stops centered at (10, 10), r=10
    let stops_3 = vec![
        GradientStop {
            offset: 0.0,
            color: Color::new(1.0, 0.0, 0.0, 1.0),
        },
        GradientStop {
            offset: 0.5,
            color: Color::new(0.0, 1.0, 0.0, 1.0),
        },
        GradientStop {
            offset: 1.0,
            color: Color::new(0.0, 0.0, 1.0, 1.0),
        },
    ];
    let rad = Paint::RadialGradient {
        cx: 10.0,
        cy: 10.0,
        r: 10.0,
        fx: 10.0,
        fy: 10.0,
        spread: SpreadMode::Pad,
        stops: stops_3.clone(),
        transform: Matrix::IDENTITY,
    };
    // Center: red; r=5: green; r=10: blue
    assert!((rad.sample_at(Point::new(10.0, 10.0)).r - 1.0).abs() < 1e-5);
    assert!((rad.sample_at(Point::new(15.0, 10.0)).g - 1.0).abs() < 1e-5);
    assert!((rad.sample_at(Point::new(20.0, 10.0)).b - 1.0).abs() < 1e-5);

    // Zero-length gradient vector uses last stop color per SVG 1.1
    let zero_vec = Paint::LinearGradient {
        x1: 5.0,
        y1: 5.0,
        x2: 5.0,
        y2: 5.0,
        spread: SpreadMode::Pad,
        stops: stops_3.clone(),
        transform: Matrix::IDENTITY,
    };
    assert!((zero_vec.sample_pixel(0, 0).b - 1.0).abs() < 1e-5);

    // Invalid stops rejected
    let out_of_order = Paint::LinearGradient {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        spread: SpreadMode::Pad,
        stops: vec![
            GradientStop {
                offset: 0.8,
                color: Color::BLACK,
            },
            GradientStop {
                offset: 0.2,
                color: Color::WHITE,
            },
        ],
        transform: Matrix::IDENTITY,
    };
    assert!(out_of_order.validate().is_err());

    let out_of_range = Paint::LinearGradient {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        spread: SpreadMode::Pad,
        stops: vec![GradientStop {
            offset: 1.5,
            color: Color::BLACK,
        }],
        transform: Matrix::IDENTITY,
    };
    assert!(out_of_range.validate().is_err());
}
