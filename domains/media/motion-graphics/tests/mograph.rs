use std::path::PathBuf;

use motion_graphics::{
    eval_expression, hash_frame_rgba8, ConfigError, CubicBezierEase, CurveError, ExprContext,
    ExprError, LayerContent, MoGraphConfig, MotionComp, MotionLayer, SceneError, Transform2D,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn mograph_inventory_and_rejections() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_expr_ops, 512);
    assert_eq!(MoGraphConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
    assert_eq!(CubicBezierEase::new(-0.1, 0.0, 0.5, 1.0), Err(CurveError::InvalidControlPoint));
}

#[test]
fn mograph_bezier_easing_reference() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let ease = CubicBezierEase::EASE_IN_OUT;
    // Independently check x(u) == t and exact midpoint symmetry y(0.5) == 0.5
    assert!((ease.eval(0.0).unwrap() - 0.0).abs() <= cfg.curve_tol);
    assert!((ease.eval(0.5).unwrap() - 0.5).abs() <= cfg.curve_tol);
    assert!((ease.eval(1.0).unwrap() - 1.0).abs() <= cfg.curve_tol);

    // Non-trivial parameter u = 0.25 -> sample_x(0.25), verify eval(x(0.25)) matches sample_y(0.25)
    let x_ref = ease.sample_x(0.25);
    let y_ref = ease.sample_y(0.25);
    let y_eval = ease.eval(x_ref).unwrap();
    assert!((y_eval - y_ref).abs() <= cfg.curve_tol);
}

#[test]
fn mograph_expression_eval_and_limits() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let ctx = ExprContext { t: 0.5, index: 2.0, duration: 2.0 };
    let v = eval_expression("lerp(10.0, 30.0, smoothstep(0.0, duration, t + index * 0.25))", ctx, cfg.max_expr_ops).unwrap();
    let u = ((0.5_f64 + 2.0 * 0.25) / 2.0).clamp(0.0, 1.0);
    let expected = 10.0 + 20.0 * (u * u * (3.0 - 2.0 * u));
    assert!((v - expected).abs() <= cfg.expr_tol);

    // Fail-closed controls: div-by-zero, unknown symbol, op limit
    assert!(matches!(eval_expression("1.0 / (t - 0.5)", ctx, cfg.max_expr_ops), Err(ExprError::MathDomain(_))));
    assert!(matches!(eval_expression("foo + 1", ctx, cfg.max_expr_ops), Err(ExprError::UnknownSymbol(_))));
    assert_eq!(eval_expression("1+2+3+4+5", ctx, 4), Err(ExprError::OpLimitExceeded));
}

#[test]
fn mograph_shape_trim_and_text_animator() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut comp = MotionComp::new(128, 64, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 2.0).unwrap();
    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D { tx: 20.0, ty: 32.0, ..Transform2D::default() },
        tx_expr: Some("t * 10.0".into()),
        ty_expr: None,
        content: LayerContent::RectShape {
            width: 80.0,
            height: 6.0,
            trim_start: 0.0,
            trim_end: 0.5,
            rgba: [240, 200, 40, 255],
        },
    })
    .unwrap();
    comp.add_layer(MotionLayer {
        id: 1,
        parent: Some(0),
        transform: Transform2D { tx: 0.0, ty: -10.0, ..Transform2D::default() },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::TextAnimator {
            text: "ABC".into(),
            glyph_advance: 14.0,
            glyph_size: 8.0,
            stagger_per_glyph: 0.2,
            anim_duration: 0.3,
            lift_y: -12.0,
            rgba: [255, 255, 255, 255],
        },
    })
    .unwrap();

    let w_mid = comp.eval_world_transforms(0.25).unwrap();
    let glyphs = comp.sample_glyphs(1, w_mid[1], 0.25);
    assert_eq!(glyphs.len(), 3);
    // Stagger order: glyph 0 has higher opacity and settled closer to target y than glyph 2
    assert!(glyphs[0].2 > glyphs[1].2 && glyphs[1].2 >= glyphs[2].2);

    // Cycle check fails closed
    comp.layers[0].parent = Some(1);
    assert_eq!(comp.eval_world_transforms(0.25), Err(SceneError::CycleDetected));
}

#[test]
fn mograph_title_sequence_render_determinism() {
    let cfg = MoGraphConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let build = || {
        let mut comp = MotionComp::new(160, 90, cfg.max_dim, cfg.max_layers, cfg.max_expr_ops, 1.5).unwrap();
        comp.add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D { tx: 80.0, ty: 56.0, ..Transform2D::default() },
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::RectShape {
                width: 100.0,
                height: 4.0,
                trim_start: 0.0,
                trim_end: 1.0,
                rgba: [80, 190, 255, 255],
            },
        })
        .unwrap();
        comp.add_layer(MotionLayer {
            id: 1,
            parent: Some(0),
            transform: Transform2D { tx: -40.0, ty: -18.0, ..Transform2D::default() },
            tx_expr: Some("sin(t * 3.14159) * 4.0".into()),
            ty_expr: None,
            content: LayerContent::TextAnimator {
                text: "FORGE".into(),
                glyph_advance: 18.0,
                glyph_size: 10.0,
                stagger_per_glyph: 0.1,
                anim_duration: 0.4,
                lift_y: -14.0,
                rgba: [245, 248, 255, 255],
            },
        })
        .unwrap();
        comp
    };
    let c1 = build();
    let c2 = build();
    let f1 = c1.render_frame(0.6).unwrap();
    let f2 = c2.render_frame(0.6).unwrap();
    assert_eq!(hash_frame_rgba8(&f1), hash_frame_rgba8(&f2));
}
