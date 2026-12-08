use vector2d::geom::Matrix;
use vector2d::paint::{Color, GradientStop, Paint, SpreadMode};
use vector2d::path::{FillRule, Path};
use vector2d::render::render;
use vector2d::scene::{ClipDef, DrawCmd, GradientDef, PaintRef, Scene};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.move_to(x, y);
    p.line_to(x + w, y);
    p.line_to(x + w, y + h);
    p.line_to(x, y + h);
    p.close();
    p
}

#[test]
fn render_scene_matches_hand_image() {
    // Scene 1: 64x64 white background, filled red rectangle [16,48)x[16,48),
    // stroked with 4px blue butt-cap outline along [16,48)x[16,48).
    let mut s1 = Scene::new(64, 64, Color::WHITE);
    let p1 = rect_path(16.0, 16.0, 32.0, 32.0);
    s1.commands.push(DrawCmd::Fill {
        id: "r_fill".to_owned(),
        paint: PaintRef::Solid(Color::new(1.0, 0.0, 0.0, 1.0)),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: p1.clone(),
    });
    s1.commands.push(DrawCmd::Stroke {
        id: "r_stroke".to_owned(),
        paint: PaintRef::Solid(Color::new(0.0, 0.0, 1.0, 1.0)),
        style: StrokeStyle {
            width: 4.0,
            cap: LineCap::Square,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        },
        opacity: 1.0,
        clip: None,
        transform: Matrix::IDENTITY,
        path: p1,
    });
    let img1 = render(&s1, 64, 64).unwrap();
    // Outside rect+stroke: white (255, 255, 255, 255)
    assert_eq!(img1.pixel(5, 5), [255, 255, 255, 255]);
    // On stroke border (16, 16): blue (0, 0, 255, 255)
    assert_eq!(img1.pixel(16, 16), [0, 0, 255, 255]);
    // Inside fill away from stroke (32, 32): red (255, 0, 0, 255)
    assert_eq!(img1.pixel(32, 32), [255, 0, 0, 255]);

    // Scene 2: 64x64 linear gradient clipped by [20,44)x[20,44)
    let mut s2 = Scene::new(64, 64, Color::BLACK);
    s2.gradients.push(GradientDef {
        id: "lg".to_owned(),
        paint: Paint::LinearGradient {
            x1: 20.0,
            y1: 0.0,
            x2: 44.0,
            y2: 0.0,
            spread: SpreadMode::Pad,
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: Color::new(0.0, 1.0, 0.0, 1.0),
                },
                GradientStop {
                    offset: 1.0,
                    color: Color::new(0.0, 0.0, 1.0, 1.0),
                },
            ],
            transform: Matrix::IDENTITY,
        },
    });
    s2.clips.push(ClipDef {
        id: "c".to_owned(),
        fill_rule: FillRule::NonZero,
        parent_clip: None,
        transform: Matrix::IDENTITY,
        path: rect_path(20.0, 20.0, 24.0, 24.0),
    });
    s2.commands.push(DrawCmd::Fill {
        id: "g_rect".to_owned(),
        paint: PaintRef::Gradient("lg".to_owned()),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: Some("c".to_owned()),
        transform: Matrix::IDENTITY,
        path: rect_path(0.0, 0.0, 64.0, 64.0),
    });
    let img2 = render(&s2, 64, 64).unwrap();
    // Outside clip -> black background
    assert_eq!(img2.pixel(10, 10), [0, 0, 0, 255]);
    // Inside clip midpoint x=32 (center 32.5 -> t = 12.5 / 24.0 = 0.52083)
    let mid = img2.pixel(32, 32);
    assert!(mid[1].abs_diff(122) <= 2 && mid[2].abs_diff(133) <= 2, "mid={mid:?}");

    // Scene 3: 50% opacity red over solid green background -> (128, 128, 0, 255)
    let mut s3 = Scene::new(64, 64, Color::new(0.0, 1.0, 0.0, 1.0));
    s3.commands.push(DrawCmd::Fill {
        id: "half".to_owned(),
        paint: PaintRef::Solid(Color::new(1.0, 0.0, 0.0, 1.0)),
        fill_rule: FillRule::NonZero,
        opacity: 0.5,
        clip: None,
        transform: Matrix::IDENTITY,
        path: rect_path(0.0, 0.0, 64.0, 64.0),
    });
    let img3 = render(&s3, 64, 64).unwrap();
    let p3 = img3.pixel(32, 32);
    assert_eq!(p3, [128, 128, 0, 255]);
}
