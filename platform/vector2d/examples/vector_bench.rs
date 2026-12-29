use std::hint::black_box;
use std::time::Instant;

use vector2d::flatten::flatten;
use vector2d::geom::Matrix;
use vector2d::paint::{Color, GradientStop, Paint, SpreadMode};
use vector2d::path::{FillRule, Path};
use vector2d::raster::fill;
use vector2d::render::{DEFAULT_FLATTEN_TOLERANCE, render};
use vector2d::scene::{ClipDef, DrawCmd, GradientDef, PaintRef, Scene};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn fnv1a_f32s(vals: &[f32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &v in vals {
        for b in v.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let mut p = Path::new();
    let k = r * 0.552_284_8;
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    p.close();
    p
}

fn wavy_badge(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
    let mut p = Path::new();
    let n = 8;
    for i in 0..n {
        let a0 = (i as f32) * std::f32::consts::TAU / (n as f32);
        let a1 = ((i + 1) as f32) * std::f32::consts::TAU / (n as f32);
        let am = 0.5 * (a0 + a1);
        let x0 = cx + rx * a0.cos();
        let y0 = cy + ry * a0.sin();
        let xm = cx + rx * 1.25 * am.cos();
        let ym = cy + ry * 1.25 * am.sin();
        let x1 = cx + rx * a1.cos();
        let y1 = cy + ry * a1.sin();
        if i == 0 {
            p.move_to(x0, y0);
        }
        p.quad_to(xm, ym, x1, y1);
    }
    p.close();
    p
}

fn build_scene_1080p() -> Scene {
    let w = 1920;
    let h = 1080;
    let mut scene = Scene::new(w, h, Color::new(0.08, 0.1, 0.14, 1.0));

    scene.gradients.push(GradientDef {
        id: "bg_lin".to_owned(),
        paint: Paint::LinearGradient {
            x1: 0.0,
            y1: 0.0,
            x2: 1920.0,
            y2: 1080.0,
            spread: SpreadMode::Reflect,
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: Color::new(0.10, 0.16, 0.28, 1.0),
                },
                GradientStop {
                    offset: 0.5,
                    color: Color::new(0.18, 0.28, 0.42, 1.0),
                },
                GradientStop {
                    offset: 1.0,
                    color: Color::new(0.06, 0.10, 0.18, 1.0),
                },
            ],
            transform: Matrix::translate(12.0, -8.0),
        },
    });
    scene.gradients.push(GradientDef {
        id: "glow_rad".to_owned(),
        paint: Paint::RadialGradient {
            cx: 960.0,
            cy: 540.0,
            r: 420.0,
            fx: 860.0,
            fy: 460.0,
            spread: SpreadMode::Pad,
            stops: vec![
                GradientStop {
                    offset: 0.0,
                    color: Color::new(1.0, 0.85, 0.45, 0.85),
                },
                GradientStop {
                    offset: 0.6,
                    color: Color::new(0.95, 0.35, 0.25, 0.45),
                },
                GradientStop {
                    offset: 1.0,
                    color: Color::new(0.1, 0.1, 0.2, 0.0),
                },
            ],
            transform: Matrix::scale(1.05, 0.98),
        },
    });

    scene.clips.push(ClipDef {
        id: "viewport_card".to_owned(),
        fill_rule: FillRule::NonZero,
        parent_clip: None,
        transform: Matrix::IDENTITY,
        path: rounded_rect(40.0, 40.0, 1840.0, 1000.0, 32.0),
    });

    // Background linear gradient + radial glow
    scene.commands.push(DrawCmd::Fill {
        id: "bg".to_owned(),
        paint: PaintRef::Gradient("bg_lin".to_owned()),
        fill_rule: FillRule::NonZero,
        opacity: 1.0,
        clip: Some("viewport_card".to_owned()),
        transform: Matrix::IDENTITY,
        path: rounded_rect(40.0, 40.0, 1840.0, 1000.0, 32.0),
    });
    scene.commands.push(DrawCmd::Fill {
        id: "glow".to_owned(),
        paint: PaintRef::Gradient("glow_rad".to_owned()),
        fill_rule: FillRule::NonZero,
        opacity: 0.9,
        clip: Some("viewport_card".to_owned()),
        transform: Matrix::IDENTITY,
        path: rounded_rect(500.0, 120.0, 920.0, 840.0, 120.0),
    });

    // 62 UI cards, wavy badges, and strokes spread across 1080p
    for i in 0..31 {
        let col = (i % 8) as f32;
        let row = (i / 8) as f32;
        let x = 80.0 + col * 220.0;
        let y = 90.0 + row * 230.0;
        let card = rounded_rect(x, y, 190.0, 180.0, 18.0);
        let paint = if i % 5 == 0 {
            PaintRef::Gradient("bg_lin".to_owned())
        } else {
            PaintRef::Solid(Color::new(
                0.2 + 0.02 * (i as f32),
                0.35 + 0.015 * ((i * 3 % 11) as f32),
                0.55 + 0.01 * ((i * 7 % 13) as f32),
                0.88,
            ))
        };
        scene.commands.push(DrawCmd::Fill {
            id: format!("card_{i}"),
            paint,
            fill_rule: FillRule::NonZero,
            opacity: 0.92,
            clip: if i % 3 == 0 {
                Some("viewport_card".to_owned())
            } else {
                None
            },
            transform: Matrix::IDENTITY,
            path: card,
        });
        let badge = wavy_badge(x + 95.0, y + 90.0, 48.0, 42.0);
        if i % 2 == 0 {
            scene.commands.push(DrawCmd::Fill {
                id: format!("badge_f_{i}"),
                paint: PaintRef::Solid(Color::new(0.95, 0.6, 0.2, 0.95)),
                fill_rule: FillRule::EvenOdd,
                opacity: 1.0,
                clip: None,
                transform: Matrix::IDENTITY,
                path: badge,
            });
        } else {
            scene.commands.push(DrawCmd::Stroke {
                id: format!("badge_s_{i}"),
                paint: PaintRef::Solid(Color::new(0.9, 0.95, 1.0, 0.9)),
                style: StrokeStyle {
                    width: 3.5,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                },
                opacity: 1.0,
                clip: None,
                transform: Matrix::IDENTITY,
                path: badge,
            });
        }
    }

    scene
}

fn main() {
    let scene = build_scene_1080p();

    // Warmup + 3 timed renders of 1080p 64-command scene
    let warm = render(black_box(&scene), 1920, 1080).unwrap();
    let render_hash = fnv1a_bytes(&warm.data);
    let mut best_render_ms = f64::INFINITY;
    for _ in 0..3 {
        let t0 = Instant::now();
        let img = render(black_box(&scene), 1920, 1080).unwrap();
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(&img.data);
        best_render_ms = best_render_ms.min(dt);
    }

    // Complex flattened multi-contour path raster::fill at 1080p
    let mut polys = Vec::new();
    for i in 0..64 {
        let col = (i % 8) as f32;
        let row = (i / 8) as f32;
        let p = wavy_badge(120.0 + col * 230.0, 80.0 + row * 130.0, 70.0, 48.0);
        polys.extend(flatten(&p, Matrix::IDENTITY, DEFAULT_FLATTEN_TOLERANCE).unwrap());
    }
    let edge_count: usize = polys.iter().map(|p| p.points.len()).sum();
    let warm_mask = fill(black_box(&polys), FillRule::NonZero, 1920, 1080);
    let fill_hash = fnv1a_f32s(&warm_mask.coverage);
    let mut best_fill_ms = f64::INFINITY;
    for _ in 0..5 {
        let t0 = Instant::now();
        let mask = fill(black_box(&polys), FillRule::NonZero, 1920, 1080);
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(&mask.coverage);
        best_fill_ms = best_fill_ms.min(dt);
    }

    println!(
        "render_1080p_64cmds={best_render_ms:.3}ms hash={render_hash:#018x} | raster_fill_1080p_64badges({edge_count}pts)={best_fill_ms:.3}ms hash={fill_hash:#018x}"
    );
}
