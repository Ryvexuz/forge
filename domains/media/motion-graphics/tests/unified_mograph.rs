use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use mediaio::video::VideoFrame;
use mediaio::yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel};
use motion_graphics::title::{Title, TitleKey};
use motion_graphics::{
    CubicBezierEase, GlyphAnimator, LayerContent, MoGraphConfig, MotionComp, MotionLayer,
    SceneError, ShapedTextStyle, Transform2D, TrimMode, TrimPath, alpha_over_rgba8,
    hash_frame_rgba8, path_arc_length, trim_path,
};
use text::font::FontFace;
use text::shape::{ScriptTag, TextDirection};
use timeline::time::{Rate, Time};
use vector2d::path::{FillRule, Path, PathCmd};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_multilingual_fonts() -> Vec<FontFace> {
    let fonts_dir = crate_dir().join("../../../platform/text/tests/fonts");
    [
        "latin_regular.ttf",
        "latin_bold.ttf",
        "arabic.ttf",
        "hebrew.ttf",
        "devanagari.ttf",
    ]
    .iter()
    .map(|name| FontFace::from_file(&fonts_dir.join(name)).expect("load bundled font"))
    .collect()
}

fn make_cubic_ribbon_path() -> Path {
    let mut p = Path::new();
    p.move_to(24.0, 140.0);
    p.cubic_to(90.0, 20.0, 210.0, 200.0, 296.0, 96.0);
    p
}

fn make_quad_badge_path() -> Path {
    let mut p = Path::new();
    p.move_to(20.0, 152.0);
    p.quad_to(160.0, 122.0, 300.0, 152.0);
    p
}

fn make_closed_pill_path() -> Path {
    let mut p = Path::new();
    p.move_to(32.0, 30.0);
    p.line_to(288.0, 30.0);
    p.cubic_to(304.0, 30.0, 304.0, 108.0, 288.0, 108.0);
    p.line_to(32.0, 108.0);
    p.cubic_to(16.0, 108.0, 16.0, 30.0, 32.0, 30.0);
    p.close();
    p
}

fn build_multilayer_unicode_title_comp(fonts: Vec<FontFace>) -> MotionComp {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut comp =
        MotionComp::new(320, 180, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 2.0).unwrap();
    for f in fonts {
        comp.add_font(f);
    }

    // Layer 0: Semi-opaque filled + stroked Bezier pill backdrop with animated trim-path border.
    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D::default(),
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: make_closed_pill_path(),
            trim: TrimPath::new(0.0, 1.0, 0.0, TrimMode::Sequential),
            trim_start_expr: None,
            trim_end_expr: Some("clamp(t / 1.2, 0.05, 1.0)".into()),
            trim_offset_expr: Some("t * 0.15".into()),
            fill_rgba: Some([18, 36, 64, 210]),
            fill_rule: FillRule::NonZero,
            stroke_rgba: Some([255, 184, 64, 255]),
            stroke_style: StrokeStyle {
                width: 4.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 1.0,
        },
    })
    .unwrap();

    // Layer 1: Arbitrary cubic Bezier ribbon animated with trim_end + trim_offset.
    comp.add_layer(MotionLayer {
        id: 1,
        parent: None,
        transform: Transform2D::default(),
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: make_cubic_ribbon_path(),
            trim: TrimPath::new(0.0, 0.5, 0.0, TrimMode::Sequential),
            trim_start_expr: Some("clamp((t - 0.6) * 0.3, 0.0, 0.3)".into()),
            trim_end_expr: Some("clamp(t / 1.0, 0.0, 1.0)".into()),
            trim_offset_expr: None,
            fill_rgba: None,
            fill_rule: FillRule::NonZero,
            stroke_rgba: Some([92, 228, 212, 255]),
            stroke_style: StrokeStyle {
                width: 5.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 1.0,
        },
    })
    .unwrap();

    // Layer 2: Multi-script Unicode shaped heading (Latin ligature + Hebrew + Arabic + Devanagari)
    // with per-glyph position, scale, rotation, opacity, and tracking animators.
    let mut heading_style = ShapedTextStyle::new("fi שלום سلام नमस्ते", 26.0, [255, 248, 232, 255]);
    heading_style.prefer_bold = true;
    heading_style.stroke_rgba = Some([12, 20, 32, 255]);
    heading_style.stroke_width = 0.8;
    heading_style.animator = GlyphAnimator {
        stagger_per_glyph: 0.04,
        anim_duration: 0.35,
        start_time: 0.05,
        ease: CubicBezierEase::EASE_IN_OUT,
        offset_x: 6.0,
        offset_y: -18.0,
        start_scale_x: 0.4,
        start_scale_y: 0.4,
        start_rotation_rad: 0.45,
        start_opacity: 0.0,
        end_opacity: 1.0,
        start_tracking: 6.0,
        end_tracking: 1.5,
        range_start: 0.0,
        range_end: 1.0,
    };
    comp.add_layer(MotionLayer {
        id: 2,
        parent: Some(0),
        transform: Transform2D {
            tx: 34.0,
            ty: 78.0,
            ..Transform2D::default()
        },
        tx_expr: Some("sin(t * pi) * 3.0".into()),
        ty_expr: None,
        content: LayerContent::ShapedText {
            style: heading_style,
            opacity: 1.0,
        },
    })
    .unwrap();

    // Layer 3: Quadratic Bezier underline accent parented to layer 0.
    comp.add_layer(MotionLayer {
        id: 3,
        parent: Some(0),
        transform: Transform2D::default(),
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: make_quad_badge_path(),
            trim: TrimPath::new(0.0, 1.0, 0.0, TrimMode::Sequential),
            trim_start_expr: None,
            trim_end_expr: Some("clamp(t / 1.5, 0.0, 1.0)".into()),
            trim_offset_expr: None,
            fill_rgba: None,
            fill_rule: FillRule::NonZero,
            stroke_rgba: Some([255, 110, 140, 255]),
            stroke_style: StrokeStyle {
                width: 3.5,
                cap: LineCap::Square,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
            opacity: 0.95,
        },
    })
    .unwrap();

    comp
}

fn count_diff_pixels(a: &[[u8; 4]], b: &[[u8; 4]]) -> usize {
    a.iter().zip(b.iter()).filter(|(x, y)| x != y).count()
}

fn count_non_transparent(pixels: &[[u8; 4]]) -> usize {
    pixels.iter().filter(|p| p[3] > 0).count()
}

#[test]
fn bezier_trim_path_arc_length_subdivision_and_pixel_progression() {
    let cubic = make_cubic_ribbon_path();
    let total_len = path_arc_length(&cubic).unwrap();
    assert!(
        total_len > 250.0,
        "expected substantial cubic arc length, got {total_len}"
    );

    // Half trim should yield half the arc length and retain CubicTo commands.
    let half = trim_path(&cubic, TrimPath::new(0.0, 0.5, 0.0, TrimMode::Sequential)).unwrap();
    assert!(
        half.cmds
            .iter()
            .any(|c| matches!(c, PathCmd::CubicTo { .. })),
        "trimmed cubic Bezier must preserve CubicTo segments"
    );
    let half_len = path_arc_length(&half).unwrap();
    assert!(
        (half_len - 0.5 * total_len).abs() / total_len < 0.005,
        "half_len={half_len} expected ~{}",
        0.5 * total_len
    );

    // Offset wrap-around on a closed cubic path preserves span length cleanly.
    let closed = make_closed_pill_path();
    let closed_len = path_arc_length(&closed).unwrap();
    let wrapped = trim_path(
        &closed,
        TrimPath::new(0.0, 0.35, 0.85, TrimMode::Sequential),
    )
    .unwrap();
    let wrapped_len = path_arc_length(&wrapped).unwrap();
    assert!(
        (wrapped_len - 0.35 * closed_len).abs() / closed_len < 0.01,
        "wrapped_len={wrapped_len} expected ~{}",
        0.35 * closed_len
    );

    // Quadratic Bezier trim preserves QuadTo commands and length.
    let quad = make_quad_badge_path();
    let quad_len = path_arc_length(&quad).unwrap();
    let quad_mid = trim_path(&quad, TrimPath::new(0.2, 0.8, 0.0, TrimMode::Sequential)).unwrap();
    assert!(
        quad_mid
            .cmds
            .iter()
            .any(|c| matches!(c, PathCmd::QuadTo { .. }))
    );
    let quad_mid_len = path_arc_length(&quad_mid).unwrap();
    assert!(
        (quad_mid_len - 0.6 * quad_len).abs() / quad_len < 0.005,
        "quad_mid_len={quad_mid_len} expected ~{}",
        0.6 * quad_len
    );

    // Simultaneous mode trims each subpath independently.
    let mut multi = Path::new();
    multi.move_to(0.0, 0.0);
    multi.line_to(100.0, 0.0);
    multi.move_to(0.0, 20.0);
    multi.line_to(100.0, 20.0);
    let sim = trim_path(&multi, TrimPath::new(0.0, 0.5, 0.0, TrimMode::Simultaneous)).unwrap();
    let sim_len = path_arc_length(&sim).unwrap();
    assert!((sim_len - 100.0).abs() < 1e-3);

    // Fail closed on non-finite trim parameter.
    assert!(matches!(
        trim_path(
            &cubic,
            TrimPath::new(f64::NAN, 1.0, 0.0, TrimMode::Sequential)
        ),
        Err(SceneError::InvalidParameter(_))
    ));

    // Pixel-wise trim progression across animation frames.
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut comp =
        MotionComp::new(320, 180, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 1.0).unwrap();
    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D::default(),
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: make_cubic_ribbon_path(),
            trim: TrimPath::default(),
            trim_start_expr: None,
            trim_end_expr: Some("t".into()),
            trim_offset_expr: None,
            fill_rgba: None,
            fill_rule: FillRule::NonZero,
            stroke_rgba: Some([255, 220, 80, 255]),
            stroke_style: StrokeStyle {
                width: 6.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            opacity: 1.0,
        },
    })
    .unwrap();

    let counts: Vec<usize> = [0.0, 0.25, 0.5, 0.75, 1.0]
        .into_iter()
        .map(|t| count_non_transparent(&comp.render_overlay_premultiplied(t).unwrap()))
        .collect();
    assert_eq!(counts[0], 0);
    for win in counts.windows(2) {
        assert!(
            win[1] > win[0],
            "expected strictly increasing trimmed stroke coverage, got {counts:?}"
        );
    }
}

#[test]
fn multilayer_unicode_shaped_text_animator_and_frame_variance() {
    let fonts = load_multilingual_fonts();
    let comp = build_multilayer_unicode_title_comp(fonts);

    // Inspect shaped Unicode glyphs at mid-animation t = 0.30.
    let worlds = comp.eval_world_transforms(0.30).unwrap();
    let glyphs = comp.sample_shaped_glyphs(2, worlds[2], 0.30).unwrap();
    assert!(
        glyphs.len() >= 12,
        "expected multi-script shaped glyphs, got {}",
        glyphs.len()
    );

    // Zero .notdef across all 4 scripts.
    for g in &glyphs {
        assert_ne!(
            g.glyph_id, 0,
            "unexpected .notdef glyph at index {}",
            g.index
        );
    }
    let scripts: HashSet<_> = glyphs.iter().map(|g| g.script).collect();
    assert!(scripts.contains(&ScriptTag::Latin));
    assert!(scripts.contains(&ScriptTag::Hebrew));
    assert!(scripts.contains(&ScriptTag::Arabic));
    assert!(scripts.contains(&ScriptTag::Devanagari));

    let dirs: HashSet<_> = glyphs.iter().map(|g| g.direction).collect();
    assert!(dirs.contains(&TextDirection::Ltr));
    assert!(dirs.contains(&TextDirection::Rtl));

    let font_ids: BTreeSet<_> = glyphs.iter().map(|g| g.font_index).collect();
    assert!(
        font_ids.len() >= 4,
        "expected fallback across >= 4 fonts, got {font_ids:?}"
    );

    // Verify per-glyph animator stagger order at t = 0.30:
    // Glyph 0 is further along than the last glyph in progress, opacity, scale, and rotation.
    let first = &glyphs[0];
    let last = glyphs.last().unwrap();
    assert!(first.progress > last.progress);
    assert!(first.opacity > last.opacity);
    assert!(first.scale_x > last.scale_x);
    assert!(first.rotation_rad.abs() < last.rotation_rad.abs());

    // Verify pixel-wise animation across multiple timestamps (both trim-path and per-glyph text motion).
    let times = [0.05, 0.30, 0.60, 1.00, 1.50];
    let frames: Vec<Vec<[u8; 4]>> = times
        .iter()
        .map(|&t| comp.render_overlay_premultiplied(t).unwrap())
        .collect();
    let hashes: Vec<u64> = frames.iter().map(|f| hash_frame_rgba8(f)).collect();

    for (i, f) in frames.iter().enumerate() {
        let lit = count_non_transparent(f);
        assert!(
            lit > 100,
            "frame {i} (t={}) unexpectedly empty: {lit} px",
            times[i]
        );
    }
    let lit_start = count_non_transparent(&frames[0]);
    let lit_end = count_non_transparent(frames.last().unwrap());
    assert!(
        lit_end > lit_start * 5 && lit_end > 5000,
        "expected title sequence coverage to grow substantially: start={lit_start}, end={lit_end}"
    );
    for i in 0..frames.len() - 1 {
        assert_ne!(
            hashes[i],
            hashes[i + 1],
            "adjacent frames t={} and t={} rendered identically",
            times[i],
            times[i + 1]
        );
        let diff = count_diff_pixels(&frames[i], &frames[i + 1]);
        assert!(
            diff > 200,
            "expected visible animation delta between t={} and t={}, got only {diff} px",
            times[i],
            times[i + 1]
        );
    }

    // Isolated pixel-wise per-glyph animator verification: 0 px before start_time, strictly growing
    // lit glyph coverage and changing pixel hashes as staggered Unicode glyphs animate in.
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut text_only =
        MotionComp::new(320, 120, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 2.0).unwrap();
    for f in load_multilingual_fonts() {
        text_only.add_font(f);
    }
    let mut style = ShapedTextStyle::new("fi שלום سلام नमस्ते", 28.0, [255, 255, 255, 255]);
    style.animator = GlyphAnimator {
        stagger_per_glyph: 0.05,
        anim_duration: 0.25,
        start_time: 0.05,
        ease: CubicBezierEase::EASE_IN_OUT,
        offset_x: 8.0,
        offset_y: -20.0,
        start_scale_x: 0.35,
        start_scale_y: 0.35,
        start_rotation_rad: 0.5,
        start_opacity: 0.0,
        end_opacity: 1.0,
        start_tracking: 6.0,
        end_tracking: 1.0,
        range_start: 0.0,
        range_end: 1.0,
    };
    text_only
        .add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D {
                tx: 24.0,
                ty: 72.0,
                ..Transform2D::default()
            },
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::ShapedText {
                style,
                opacity: 1.0,
            },
        })
        .unwrap();
    let text_counts: Vec<usize> = [0.0, 0.20, 0.50, 0.90, 1.40]
        .into_iter()
        .map(|t| count_non_transparent(&text_only.render_overlay_premultiplied(t).unwrap()))
        .collect();
    assert_eq!(
        text_counts[0], 0,
        "expected 0 lit pixels before animator start_time"
    );
    for win in text_counts.windows(2) {
        assert!(
            win[1] > win[0],
            "expected strictly increasing Unicode glyph pixel coverage, got {text_counts:?}"
        );
    }

    // Fail-closed check: ShapedText without loaded fonts returns NoFontLoaded.
    let mut no_font_comp =
        MotionComp::new(160, 90, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 1.0).unwrap();
    no_font_comp
        .add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D::default(),
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::ShapedText {
                style: ShapedTextStyle::new("שלום", 20.0, [255, 255, 255, 255]),
                opacity: 1.0,
            },
        })
        .unwrap();
    assert_eq!(
        no_font_comp.render_frame(0.5),
        Err(SceneError::NoFontLoaded)
    );
}

#[test]
fn reflect_round_trip_preserves_multilayer_unicode_and_rendered_pixels() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let comp = build_multilayer_unicode_title_comp(load_multilingual_fonts());

    let serialized = comp.save_reflect_text().unwrap();
    assert!(serialized.starts_with("reflect value 1\n"));
    assert!(serialized.contains("שלום"));
    assert!(serialized.contains("سلام"));
    assert!(serialized.contains("नमस्ते"));

    let reloaded = MotionComp::load_reflect_text_with_fonts(
        &serialized,
        cfg.max_dim,
        load_multilingual_fonts(),
    )
    .unwrap();

    // Structural equality across every layer, Bezier command, trim parameter, Unicode string & animator.
    assert_eq!(reloaded.width, comp.width);
    assert_eq!(reloaded.height, comp.height);
    assert_eq!(reloaded.duration, comp.duration);
    assert_eq!(reloaded.background(), comp.background());
    assert_eq!(reloaded.layers, comp.layers);

    // Bit-for-bit identical rendered frames across animation time.
    for t in [0.10, 0.45, 0.90, 1.40] {
        let orig_frame = comp.render_frame(t).unwrap();
        let load_frame = reloaded.render_frame(t).unwrap();
        assert_eq!(
            hash_frame_rgba8(&orig_frame),
            hash_frame_rgba8(&load_frame),
            "render_frame hash mismatch after reflect round-trip at t={t}"
        );
        assert_eq!(orig_frame, load_frame);

        let orig_ov = comp.render_overlay_premultiplied(t).unwrap();
        let load_ov = reloaded.render_overlay_premultiplied(t).unwrap();
        assert_eq!(orig_ov, load_ov);
    }

    // Fail-closed negative checks on tampered reflect payloads.
    assert!(MotionComp::load_reflect_text("bad header\n", cfg.max_dim).is_err());
    let bad_color = serialized.replace(
        "background_rgba = [12,16,24,255]",
        "background_rgba = [12,16,24,999]",
    );
    assert_ne!(bad_color, serialized);
    assert!(matches!(
        MotionComp::load_reflect_text(&bad_color, cfg.max_dim),
        Err(SceneError::Reflect(_))
    ));
}

fn make_gradient_video_frame(width: u32, height: u32, pts: i64) -> VideoFrame {
    let w = width as usize;
    let h = height as usize;
    let (cw, ch) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw as usize;
    let ch = ch as usize;
    let mut y = vec![0_u8; w * h];
    let mut u = vec![0_u8; cw * ch];
    let mut v = vec![0_u8; cw * ch];
    for py in 0..h {
        for px in 0..w {
            let r = ((px * 180) / w + 30) as u8;
            let g = ((py * 160) / h + 40) as u8;
            let b = (((px + py) * 120) / (w + h) + 50) as u8;
            let (ly, _, _) = rgb_to_yuv_bt709_limited(r, g, b);
            y[py * w + px] = ly;
        }
    }
    for cy in 0..ch {
        for cx in 0..cw {
            let px = (cx * 2).min(w - 1);
            let py = (cy * 2).min(h - 1);
            let r = ((px * 180) / w + 30) as u8;
            let g = ((py * 160) / h + 40) as u8;
            let b = (((px + py) * 120) / (w + h) + 50) as u8;
            let (_, cb, cr) = rgb_to_yuv_bt709_limited(r, g, b);
            u[cy * cw + cx] = cb;
            v[cy * cw + cx] = cr;
        }
    }
    VideoFrame {
        width,
        height,
        y,
        u,
        v,
        pts,
    }
}

#[test]
fn video_frame_alpha_over_preserves_transparent_bg_and_blends_porter_duff() {
    let comp = build_multilayer_unicode_title_comp(load_multilingual_fonts());
    let t = 0.85;
    let overlay = comp.render_overlay_premultiplied(t).unwrap();

    let bg = make_gradient_video_frame(320, 180, 42);
    let mut composited = bg.clone();
    comp.composite_over_video_frame(t, &mut composited).unwrap();
    assert_eq!(composited.pts, 42);

    let w = 320_usize;
    let cw = 160_usize;
    let mut transparent_cells = 0_usize;
    let mut changed_luma_pixels = 0_usize;

    for cy in 0..90_usize {
        for cx in 0..cw {
            let mut any_alpha = false;
            for dy in 0..2 {
                for dx in 0..2 {
                    let px = cx * 2 + dx;
                    let py = cy * 2 + dy;
                    if overlay[py * w + px][3] != 0 {
                        any_alpha = true;
                    }
                }
            }
            let cell = cy * cw + cx;
            if !any_alpha {
                transparent_cells += 1;
                assert_eq!(composited.u[cell], bg.u[cell], "u mutated where alpha=0");
                assert_eq!(composited.v[cell], bg.v[cell], "v mutated where alpha=0");
                for dy in 0..2 {
                    for dx in 0..2 {
                        let idx = (cy * 2 + dy) * w + (cx * 2 + dx);
                        assert_eq!(composited.y[idx], bg.y[idx], "y mutated where alpha=0");
                    }
                }
            } else {
                for dy in 0..2 {
                    for dx in 0..2 {
                        let idx = (cy * 2 + dy) * w + (cx * 2 + dx);
                        if overlay[idx][3] > 180 && composited.y[idx] != bg.y[idx] {
                            changed_luma_pixels += 1;
                        }
                    }
                }
            }
        }
    }

    assert!(
        transparent_cells > 2000,
        "expected large untouched background region"
    );
    assert!(
        changed_luma_pixels > 5000,
        "expected substantial visible foreground composite"
    );

    // Verify exact linear-light Porter-Duff Source-Over math on a known 50% alpha Bezier shape over solid bg.
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut blend_comp =
        MotionComp::new(64, 64, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 1.0).unwrap();
    let mut rect = Path::new();
    rect.move_to(16.0, 16.0);
    rect.line_to(48.0, 16.0);
    rect.line_to(48.0, 48.0);
    rect.line_to(16.0, 48.0);
    rect.close();
    blend_comp
        .add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D::default(),
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::VectorPath {
                path: rect,
                trim: TrimPath::default(),
                trim_start_expr: None,
                trim_end_expr: None,
                trim_offset_expr: None,
                fill_rgba: Some([240, 60, 40, 128]),
                fill_rule: FillRule::NonZero,
                stroke_rgba: None,
                stroke_style: StrokeStyle::default(),
                opacity: 1.0,
            },
        })
        .unwrap();

    let (bg_y, bg_u, bg_v) = rgb_to_yuv_bt709_limited(40, 120, 200);
    let mut solid_frame = VideoFrame {
        width: 64,
        height: 64,
        y: vec![bg_y; 64 * 64],
        u: vec![bg_u; 32 * 32],
        v: vec![bg_v; 32 * 32],
        pts: 7,
    };
    blend_comp
        .composite_over_video_frame(0.5, &mut solid_frame)
        .unwrap();

    let bg_rgb = yuv_bt709_limited_pixel(bg_y, bg_u, bg_v);
    let alpha = 128.0_f32 / 255.0;
    let fg = [240_u8, 60, 40];
    let expected_rgb: [u8; 3] = std::array::from_fn(|c| {
        let b = srgb_to_linear_f32(f32::from(bg_rgb[c]) / 255.0);
        let f = srgb_to_linear_f32(f32::from(fg[c]) / 255.0);
        linear_to_srgb_u8(b * (1.0 - alpha) + f * alpha)
    });
    let center_idx = 32 * 64 + 32;
    let center_cell = 16 * 32 + 16;
    let got_rgb = yuv_bt709_limited_pixel(
        solid_frame.y[center_idx],
        solid_frame.u[center_cell],
        solid_frame.v[center_cell],
    );
    for c in 0..3 {
        assert!(
            got_rgb[c].abs_diff(expected_rgb[c]) <= 2,
            "channel {c}: got {}, expected {}",
            got_rgb[c],
            expected_rgb[c]
        );
    }
    // Corner pixel outside the rectangle stays untouched.
    assert_eq!(solid_frame.y[0], bg_y);
    assert_eq!(solid_frame.u[0], bg_u);
    assert_eq!(solid_frame.v[0], bg_v);

    // Also verify RGBA8 Porter-Duff Source-Over helper.
    let rgba_over = alpha_over_rgba8(
        &[[20, 40, 80, 255], [20, 40, 80, 255]],
        &[[0, 0, 0, 0], [100, 50, 20, 128]],
    )
    .unwrap();
    assert_eq!(rgba_over[0], [20, 40, 80, 255]);
    assert_eq!(rgba_over[1][3], 255);
    assert!(rgba_over[1][0] > 100);

    // Fail-closed invalid VideoFrame layout leaves remaining planes unmodified.
    let mut bad = bg.clone();
    bad.y.pop();
    let before = bad.clone();
    assert_eq!(
        comp.composite_over_video_frame(t, &mut bad),
        Err(SceneError::InvalidVideoFrame)
    );
    assert_eq!(bad, before);
}

#[test]
fn title_lowers_to_unified_motion_comp_and_round_trips() {
    let font_bytes = include_bytes!("../../../../platform/text/tests/fonts/latin_bold.ttf");
    let frame_time = |i: i64| Time::from_frames(i, Rate::new(30, 1).unwrap()).unwrap();
    let keys: Vec<TitleKey> = [(0, 0.0), (4, 1.0), (12, 1.0), (16, 0.0)]
        .into_iter()
        .map(|(i, amount)| TitleKey {
            tick: frame_time(i).0,
            amount,
        })
        .collect();
    let title = Title::new(font_bytes, "LUMEN", "FIELD NOTES", frame_time(2), keys).unwrap();

    assert!(
        title
            .to_motion_comp(frame_time(1), 320, 180)
            .unwrap()
            .is_none()
    );
    let comp = title
        .to_motion_comp(frame_time(6), 320, 180)
        .unwrap()
        .expect("visible card");
    let ov = comp.render_overlay_premultiplied(0.0).unwrap();
    assert!(count_non_transparent(&ov) > 2000);

    let saved = comp.save_reflect_text().unwrap();
    let face = FontFace::from_bytes(font_bytes.to_vec(), 0).unwrap();
    let loaded = MotionComp::load_reflect_text_with_fonts(&saved, 3840, vec![face]).unwrap();
    assert_eq!(loaded.render_overlay_premultiplied(0.0).unwrap(), ov);
}
