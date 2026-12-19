//! GAP18-01: keyframe tracks, repeaters and linear-light temporal motion blur.

use std::collections::BTreeMap;

use mediaio::video::VideoFrame;
use motion_graphics::{
    CubicBezierEase, KeyframeInterp, KeyframeTrack, LayerContent, MAX_REPEATER_COPIES, MotionComp,
    MotionLayer, RepeaterConfig, ScalarKeyframe, SceneError, ShutterConfig, Transform2D,
    TransformTrack, TrimMode, TrimPath, expand_repeater_transforms, shutter_sample_times,
};
use vector2d::path::{FillRule, Path};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

const TPS: i64 = 705_600_000;

fn key(time: f64, value: f64, interp: KeyframeInterp) -> ScalarKeyframe {
    ScalarKeyframe {
        time,
        value,
        interp,
    }
}

fn comp(w: usize, h: usize) -> MotionComp {
    MotionComp::new(w, h, 4096, 16, 512, 2.0).unwrap()
}

fn rect_layer(id: usize, tx: f64, ty: f64, w: f64, h: f64, tx_expr: Option<&str>) -> MotionLayer {
    MotionLayer {
        id,
        parent: None,
        transform: Transform2D {
            tx,
            ty,
            ..Transform2D::default()
        },
        tx_expr: tx_expr.map(str::to_string),
        ty_expr: None,
        content: LayerContent::RectShape {
            width: w,
            height: h,
            trim_start: 0.0,
            trim_end: 1.0,
            rgba: [255, 255, 255, 255],
        },
    }
}

fn square_path(half: f32) -> Path {
    let mut p = Path::new();
    p.move_to(-half, -half);
    p.line_to(half, -half);
    p.line_to(half, half);
    p.line_to(-half, half);
    p.close();
    p
}

fn vector_layer(id: usize, tx: f64, ty: f64, tx_expr: Option<&str>, opacity: f64) -> MotionLayer {
    MotionLayer {
        id,
        parent: None,
        transform: Transform2D {
            tx,
            ty,
            ..Transform2D::default()
        },
        tx_expr: tx_expr.map(str::to_string),
        ty_expr: None,
        content: LayerContent::VectorPath {
            path: square_path(3.0),
            trim: TrimPath::new(0.0, 1.0, 0.0, TrimMode::Sequential),
            trim_start_expr: None,
            trim_end_expr: None,
            trim_offset_expr: None,
            fill_rgba: Some([240, 120, 40, 255]),
            fill_rule: FillRule::NonZero,
            stroke_rgba: None,
            stroke_style: StrokeStyle {
                width: 1.0,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
            },
            opacity,
        },
    }
}

fn gray_frame(w: u32, h: u32) -> VideoFrame {
    let (cw, ch) = VideoFrame::chroma_dimensions(w, h);
    VideoFrame {
        width: w,
        height: h,
        y: vec![90; (w * h) as usize],
        u: vec![128; (cw * ch) as usize],
        v: vec![128; (cw * ch) as usize],
        pts: 0,
    }
}

fn srgb_encode_ref(lin: f64) -> u8 {
    let c = if lin <= 0.003_130_8 {
        lin * 12.92
    } else {
        1.055 * lin.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

fn mixed_track() -> KeyframeTrack {
    KeyframeTrack::new(vec![
        key(0.0, 0.0, KeyframeInterp::Hold),
        key(0.5, 10.0, KeyframeInterp::Linear),
        key(
            1.0,
            30.0,
            KeyframeInterp::Bezier(CubicBezierEase::EASE_IN_OUT),
        ),
        key(
            2.0,
            -10.0,
            KeyframeInterp::Hermite {
                in_tangent: 40.0,
                out_tangent: -25.0,
            },
        ),
        key(3.0, 5.0, KeyframeInterp::Linear),
    ])
    .unwrap()
}

#[test]
fn keyframe_interpolation_modes_and_continuity() {
    let tr = mixed_track();
    assert_eq!(tr.keyframes().len(), 5);
    assert_eq!(tr.time_range(), (0.0, 3.0));
    // Exact key values and endpoint clamping.
    for k in tr.keyframes() {
        assert_eq!(tr.evaluate(k.time).unwrap(), k.value);
    }
    assert_eq!(tr.evaluate(-5.0).unwrap(), 0.0);
    assert_eq!(tr.evaluate(99.0).unwrap(), 5.0);

    // Hold: constant until the next key, then jumps.
    assert_eq!(tr.evaluate(0.25).unwrap(), 0.0);
    assert_eq!(tr.evaluate(0.5 - 1e-9).unwrap(), 0.0);
    // Linear midpoint.
    assert!((tr.evaluate(0.75).unwrap() - 20.0).abs() < 1e-12);
    // Bezier ease-in-out is symmetric: midpoint is the average, quarter points mirror.
    assert!((tr.evaluate(1.5).unwrap() - 10.0).abs() < 1e-9);
    let q1 = tr.evaluate(1.25).unwrap() - 30.0;
    let q3 = tr.evaluate(1.75).unwrap() - (-10.0);
    assert!((q1 + q3).abs() < 1e-9, "q1={q1} q3={q3}");
    // Ease-in: slower than linear at the first quarter.
    assert!(q1.abs() < 10.0);

    // Continuity into each key from the left (except the Hold step).
    for (t, v) in [(1.0, 30.0), (2.0, -10.0), (3.0, 5.0)] {
        assert!((tr.evaluate(t - 1e-9).unwrap() - v).abs() < 1e-6, "t={t}");
        assert!((tr.evaluate(t + 1e-9).unwrap() - v).abs() < 1e-6, "t={t}");
    }

    // Hermite: one-sided derivatives match the declared tangents (value units / second).
    let h = 1e-6;
    let d_out = (tr.evaluate(2.0 + h).unwrap() - tr.evaluate(2.0).unwrap()) / h;
    let d_in = (tr.evaluate(3.0).unwrap() - tr.evaluate(3.0 - h).unwrap()) / h;
    assert!((d_out - -25.0).abs() < 1e-3, "d_out={d_out}");
    assert!((d_in - 40.0).abs() < 1e-3, "d_in={d_in}");

    // Zero-tangent Hermite reduces to smoothstep.
    let flat = KeyframeTrack::new(vec![
        key(
            0.0,
            0.0,
            KeyframeInterp::Hermite {
                in_tangent: 0.0,
                out_tangent: 0.0,
            },
        ),
        key(2.0, 4.0, KeyframeInterp::Hold),
    ])
    .unwrap();
    let u: f64 = 0.3;
    let expect = 4.0 * u * u * (3.0 - 2.0 * u);
    assert!((flat.evaluate(0.6).unwrap() - expect).abs() < 1e-12);

    let c = KeyframeTrack::constant(7.5).unwrap();
    assert_eq!(c.evaluate(-1.0).unwrap(), 7.5);
    assert_eq!(c.evaluate(1e6).unwrap(), 7.5);
}

#[test]
fn keyframe_track_matches_timeline_curve() {
    let tr = mixed_track();
    let curve = tr.to_timeline_curve(TPS).unwrap();
    for i in -20..=340 {
        let t = f64::from(i) / 100.0;
        let ours = tr.evaluate(t).unwrap();
        let theirs = curve.evaluate(t * TPS as f64).unwrap();
        assert!(
            (ours - theirs).abs() < 1e-6,
            "t={t}: track={ours} curve={theirs}"
        );
    }
    // Same parity at a coarse tick resolution (key times are exact multiples of 1/4 s).
    let coarse = tr.to_timeline_curve(4).unwrap();
    for i in 0..=30 {
        let t = f64::from(i) / 10.0;
        let theirs = coarse.evaluate(t * 4.0).unwrap();
        assert!((tr.evaluate(t).unwrap() - theirs).abs() < 1e-6, "t={t}");
    }
}

#[test]
fn keyframe_track_rejections() {
    assert!(matches!(
        KeyframeTrack::new(vec![]),
        Err(SceneError::InvalidParameter(_))
    ));
    let lin = KeyframeInterp::Linear;
    for keys in [
        vec![key(0.0, f64::NAN, lin)],
        vec![key(f64::NAN, 0.0, lin)],
        vec![key(f64::INFINITY, 0.0, lin)],
        vec![key(0.0, 0.0, lin), key(1.0, 1.0, lin), key(0.5, 2.0, lin)],
        vec![key(0.0, 0.0, lin), key(0.0, 1.0, lin)],
        vec![key(
            0.0,
            0.0,
            KeyframeInterp::Hermite {
                in_tangent: f64::NAN,
                out_tangent: 0.0,
            },
        )],
        vec![key(
            0.0,
            0.0,
            KeyframeInterp::Bezier(CubicBezierEase {
                x1: 1.5,
                y1: 0.0,
                x2: 0.5,
                y2: 1.0,
            }),
        )],
    ] {
        assert!(
            matches!(
                KeyframeTrack::new(keys.clone()),
                Err(SceneError::InvalidParameter(_))
            ),
            "{keys:?}"
        );
    }
    let tr = mixed_track();
    assert!(matches!(
        tr.evaluate(f64::NAN),
        Err(SceneError::InvalidParameter(_))
    ));
    assert!(matches!(
        tr.to_timeline_curve(0),
        Err(SceneError::InvalidParameter(_))
    ));
    // 0.5 s and 1.0 s collapse to the same tick at 1 tick/s.
    assert!(matches!(
        tr.to_timeline_curve(1),
        Err(SceneError::InvalidParameter(_))
    ));
}

#[test]
fn transform_track_channels_opacity_and_visibility() {
    let base = Transform2D {
        tx: 1.0,
        ty: 2.0,
        sx: 3.0,
        sy: 4.0,
        rot_rad: 0.5,
    };
    let track = TransformTrack::new()
        .with_tx(
            KeyframeTrack::new(vec![
                key(0.0, 0.0, KeyframeInterp::Linear),
                key(1.0, 100.0, KeyframeInterp::Hold),
            ])
            .unwrap(),
        )
        .with_rot_rad(KeyframeTrack::constant(-1.0).unwrap())
        .with_opacity(
            KeyframeTrack::new(vec![
                key(0.0, -0.5, KeyframeInterp::Linear),
                key(1.0, 1.5, KeyframeInterp::Hold),
            ])
            .unwrap(),
        )
        .with_visibility_window(Some(0.25), Some(0.75))
        .unwrap();

    let tr = track.eval_transform(base, 0.5).unwrap();
    assert_eq!(
        tr,
        Transform2D {
            tx: 50.0,
            ty: 2.0,
            sx: 3.0,
            sy: 4.0,
            rot_rad: -1.0
        }
    );
    assert_eq!(track.eval_opacity(0.3, 0.0).unwrap(), 0.0);
    assert_eq!(track.eval_opacity(0.3, 0.5).unwrap(), 0.5);
    assert_eq!(track.eval_opacity(0.3, 1.0).unwrap(), 1.0);
    assert_eq!(TransformTrack::new().eval_opacity(0.3, 0.0).unwrap(), 0.3);
    assert_eq!(
        TransformTrack::new().eval_transform(base, 9.0).unwrap(),
        base
    );

    assert_eq!(track.visibility_window(), (Some(0.25), Some(0.75)));
    assert!(!track.is_visible(0.2));
    assert!(track.is_visible(0.25));
    assert!(track.is_visible(0.7));
    assert!(!track.is_visible(0.75));
    assert!(!track.is_visible(f64::NAN));
    assert!(TransformTrack::new().is_visible(-1e9));

    assert!(matches!(
        TransformTrack::new().with_visibility_window(Some(2.0), Some(1.0)),
        Err(SceneError::InvalidParameter(_))
    ));
    assert!(matches!(
        TransformTrack::new().with_visibility_window(Some(f64::NAN), None),
        Err(SceneError::InvalidParameter(_))
    ));
}

#[test]
fn repeater_linear_radial_geometry_and_opacity_ramp() {
    let base = Transform2D {
        tx: 10.0,
        ty: 20.0,
        ..Transform2D::default()
    };
    let lin = RepeaterConfig {
        copies: 5,
        offset: Transform2D {
            tx: 4.0,
            sx: 0.5,
            ..Transform2D::default()
        },
        start_opacity: 1.0,
        end_opacity: 0.0,
        radial_radius: 0.0,
    };
    let out = expand_repeater_transforms(base, &lin).unwrap();
    assert_eq!(out.len(), 5);
    // offset^k with scale 0.5: translations 0, 4, 4+2, 4+2+1, ... and scale 0.5^k.
    let mut expect_tx = 10.0;
    let mut step = 4.0;
    for (k, (tr, op)) in out.iter().enumerate() {
        assert!((tr.tx - expect_tx).abs() < 1e-12, "k={k}");
        assert!((tr.ty - 20.0).abs() < 1e-12);
        assert!((tr.sx - 0.5_f64.powi(k as i32)).abs() < 1e-12);
        assert!((op - (1.0 - k as f64 / 4.0)).abs() < 1e-12);
        expect_tx += step;
        step *= 0.5;
    }

    let radial = RepeaterConfig {
        copies: 8,
        radial_radius: 30.0,
        start_opacity: 0.2,
        end_opacity: 0.9,
        ..RepeaterConfig::default()
    };
    let out = expand_repeater_transforms(base, &radial).unwrap();
    for (k, (tr, op)) in out.iter().enumerate() {
        let theta = std::f64::consts::TAU * k as f64 / 8.0;
        let (dx, dy) = (tr.tx - 10.0, tr.ty - 20.0);
        assert!(((dx * dx + dy * dy).sqrt() - 30.0).abs() < 1e-9);
        assert!((dx - 30.0 * theta.cos()).abs() < 1e-9);
        assert!((dy - 30.0 * theta.sin()).abs() < 1e-9);
        assert!((tr.rot_rad - theta).abs() < 1e-12);
        assert!((op - (0.2 + 0.7 * k as f64 / 7.0)).abs() < 1e-12);
    }

    let single = expand_repeater_transforms(base, &RepeaterConfig::default()).unwrap();
    assert_eq!(single, vec![(base, 1.0)]);
    let max = RepeaterConfig {
        copies: MAX_REPEATER_COPIES,
        ..RepeaterConfig::default()
    };
    assert_eq!(expand_repeater_transforms(base, &max).unwrap().len(), 256);

    for cfg in [
        RepeaterConfig {
            copies: 0,
            ..RepeaterConfig::default()
        },
        RepeaterConfig {
            copies: 257,
            ..RepeaterConfig::default()
        },
        RepeaterConfig {
            end_opacity: 1.5,
            ..RepeaterConfig::default()
        },
        RepeaterConfig {
            radial_radius: f64::NAN,
            ..RepeaterConfig::default()
        },
        RepeaterConfig {
            radial_radius: -1.0,
            ..RepeaterConfig::default()
        },
        RepeaterConfig {
            offset: Transform2D {
                tx: f64::INFINITY,
                ..Transform2D::default()
            },
            ..RepeaterConfig::default()
        },
    ] {
        assert!(
            matches!(
                expand_repeater_transforms(base, &cfg),
                Err(SceneError::InvalidParameter(_))
            ),
            "{cfg:?}"
        );
    }
}

#[test]
fn world_transforms_with_tracks_compose_hierarchy() {
    let mut c = comp(64, 32);
    c.add_layer(rect_layer(0, 5.0, 6.0, 4.0, 4.0, Some("t * 2.0")))
        .unwrap();
    let mut child = rect_layer(1, 3.0, 0.0, 2.0, 2.0, None);
    child.parent = Some(0);
    c.add_layer(child).unwrap();

    let empty = BTreeMap::new();
    for t in [0.0, 0.4, 1.3] {
        assert_eq!(
            c.eval_world_transforms_with_tracks(t, &empty).unwrap(),
            c.eval_world_transforms(t).unwrap()
        );
    }

    let mut tracks = BTreeMap::new();
    tracks.insert(
        0,
        TransformTrack::new()
            .with_tx(
                KeyframeTrack::new(vec![
                    key(0.0, 0.0, KeyframeInterp::Linear),
                    key(1.0, 40.0, KeyframeInterp::Hold),
                ])
                .unwrap(),
            )
            .with_sx(KeyframeTrack::constant(2.0).unwrap()),
    );
    let w = c.eval_world_transforms_with_tracks(0.5, &tracks).unwrap();
    // Keyframed tx (20) replaces the static 5, then the expression adds t*2 = 1.
    assert!((w[0].tx - 21.0).abs() < 1e-12);
    assert_eq!(w[0].ty, 6.0);
    assert_eq!(w[0].sx, 2.0);
    // The child inherits the animated parent: 21 + 2*3.
    assert!((w[1].tx - 27.0).abs() < 1e-12);
    assert_eq!(w[1].sx, 2.0);

    tracks.insert(5, TransformTrack::new());
    assert!(matches!(
        c.eval_world_transforms_with_tracks(0.5, &tracks),
        Err(SceneError::InvalidParameter(_))
    ));
}

#[test]
fn track_rendering_visibility_opacity_and_repeater() {
    let mut c = comp(64, 16);
    c.set_background([0, 0, 0, 255]);
    c.add_layer(rect_layer(0, 8.0, 8.0, 4.0, 4.0, None))
        .unwrap();
    let empty = BTreeMap::new();
    assert_eq!(
        c.render_frame_with_tracks(0.3, &empty).unwrap(),
        c.render_frame(0.3).unwrap()
    );

    let mut bg_only = comp(64, 16);
    bg_only.set_background([0, 0, 0, 255]);
    let hidden = BTreeMap::from([(
        0,
        TransformTrack::new()
            .with_visibility_window(Some(1.0), None)
            .unwrap(),
    )]);
    assert_eq!(
        c.render_frame_with_tracks(0.5, &hidden).unwrap(),
        bg_only.render_frame(0.5).unwrap()
    );
    assert_eq!(
        c.render_frame_with_tracks(1.5, &hidden).unwrap(),
        c.render_frame(1.5).unwrap()
    );

    let rep = BTreeMap::from([(
        0,
        TransformTrack::new().with_repeater(RepeaterConfig {
            copies: 3,
            offset: Transform2D {
                tx: 20.0,
                ..Transform2D::default()
            },
            start_opacity: 1.0,
            end_opacity: 0.5,
            radial_radius: 0.0,
        }),
    )]);
    let img = c.render_frame_with_tracks(0.0, &rep).unwrap();
    let px = |x: usize| img[8 * 64 + x][0];
    assert_eq!(px(8), 255);
    assert!(px(28) > 100 && px(28) < 255, "{}", px(28));
    assert!(px(48) > 100 && px(48) < px(28), "{} {}", px(48), px(28));
    assert_eq!(px(18), 0);
    assert_eq!(px(38), 0);
    assert_eq!(px(60), 0);
}

#[test]
fn single_sample_and_static_scene_are_bit_identical() {
    let mut c = comp(64, 32);
    c.add_layer(rect_layer(0, 20.5, 16.0, 9.3, 7.7, Some("t * 37.0")))
        .unwrap();
    c.add_layer(vector_layer(1, 40.0, 10.0, Some("t * -13.0"), 0.6))
        .unwrap();
    let t = 0.37;

    // Centered single sample lands exactly on `t`.
    let centered = ShutterConfig::centered(180.0, 1, 24.0).unwrap();
    assert_eq!(shutter_sample_times(t, centered).unwrap(), vec![t]);
    assert_eq!(
        c.render_frame_motion_blur(t, centered).unwrap(),
        c.render_frame(t).unwrap()
    );
    assert_eq!(
        c.render_overlay_motion_blur_premultiplied(t, centered)
            .unwrap(),
        c.render_overlay_premultiplied(t).unwrap()
    );
    let mut a = gray_frame(64, 32);
    let mut b = gray_frame(64, 32);
    c.composite_motion_blur_over_video_frame(t, centered, &mut a)
        .unwrap();
    c.composite_over_video_frame(t, &mut b).unwrap();
    assert_eq!(a, b);

    // Phase 0, one sample: identical to rendering at that single sample time.
    let open = ShutterConfig::new(180.0, 0.0, 1, 24.0).unwrap();
    let ts = shutter_sample_times(t, open).unwrap();
    assert_eq!(ts.len(), 1);
    assert_eq!(
        c.render_frame_motion_blur(t, open).unwrap(),
        c.render_frame(ts[0]).unwrap()
    );

    // Static scene (no expressions): many sub-frames still reproduce the exact frame, including
    // antialiased partially transparent edge pixels of the premultiplied overlay.
    let mut s = comp(64, 32);
    s.add_layer(rect_layer(0, 20.5, 16.0, 9.3, 7.7, None))
        .unwrap();
    s.add_layer(vector_layer(1, 40.3, 10.6, None, 0.6)).unwrap();
    let many = ShutterConfig::new(270.0, -90.0, 16, 30.0).unwrap();
    let overlay = s.render_overlay_premultiplied(t).unwrap();
    assert!(overlay.iter().any(|p| p[3] > 0 && p[3] < 255));
    assert_eq!(
        s.render_frame_motion_blur(t, many).unwrap(),
        s.render_frame(t).unwrap()
    );
    assert_eq!(
        s.render_overlay_motion_blur_premultiplied(t, many).unwrap(),
        overlay
    );
    let mut a = gray_frame(64, 32);
    let mut b = gray_frame(64, 32);
    s.composite_motion_blur_over_video_frame(t, many, &mut a)
        .unwrap();
    s.composite_over_video_frame(t, &mut b).unwrap();
    assert_eq!(a, b);
}

#[test]
fn shutter_sample_times_are_stratified() {
    let cfg = ShutterConfig::new(180.0, 0.0, 4, 25.0).unwrap();
    let ts = shutter_sample_times(1.0, cfg).unwrap();
    // Shutter open for 0.02 s from t; stratum midpoints at 1/8, 3/8, 5/8, 7/8.
    let expect = [1.0025, 1.0075, 1.0125, 1.0175];
    for (a, b) in ts.iter().zip(expect) {
        assert!((a - b).abs() < 1e-12, "{a} vs {b}");
    }
    assert_eq!(cfg.interval(1.0).unwrap(), (1.0, 1.02));
    let centered = ShutterConfig::centered(360.0, 6, 24.0).unwrap();
    let ts = shutter_sample_times(2.0, centered).unwrap();
    for i in 0..3 {
        assert!(((ts[i] - 2.0) + (ts[5 - i] - 2.0)).abs() < 1e-12);
    }
    assert!(ts.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn rect_smear_is_linear_light_box_filter() {
    // A 20 px white rect over black moving 16 px per frame at 24 fps; a 360-degree shutter with
    // phase 0 and 16 samples shifts it by i + 0.5 px. Base tx 20.5 keeps every edge on a pixel
    // boundary, so each column is covered by an exact number of sub-frames.
    let mut c = comp(64, 8);
    c.set_background([0, 0, 0, 255]);
    c.add_layer(rect_layer(0, 20.5, 4.0, 20.0, 8.0, Some("t * 384.0")))
        .unwrap();
    let shutter = ShutterConfig::new(360.0, 0.0, 16, 24.0).unwrap();
    let img = c.render_frame_motion_blur(0.0, shutter).unwrap();
    for col in 0..64_i32 {
        // Column [col, col + 1] lies inside [11 + i, 31 + i] for sample i.
        let k = (0..16)
            .filter(|i| 11 + i <= col && col < 31 + i)
            .count();
        let expect = srgb_encode_ref(k as f64 / 16.0);
        let got = img[4 * 64 + col as usize];
        assert_eq!(got, [expect, expect, expect, 255], "col={col} k={k}");
    }
    // Half coverage is the linear-light midpoint (188), not the sRGB-code average (128).
    assert_eq!(srgb_encode_ref(0.5), 188);
}

#[test]
fn vector_path_smear_is_symmetric_and_bounded() {
    // Square [29, 35] centered at x = 32, moving 120 px/s; a centered 180-degree shutter at 24 fps
    // sweeps it +-1.25 px around the frame-time position, so columns 31 and 32 stay covered for
    // the whole exposure.
    let mut c = comp(64, 16);
    c.set_background([0, 0, 0, 255]);
    c.add_layer(vector_layer(0, 32.0, 8.0, Some("(t - 1.0) * 120.0"), 1.0))
        .unwrap();
    let shutter = ShutterConfig::centered(180.0, 32, 24.0).unwrap();
    let blurred = c.render_frame_motion_blur(1.0, shutter).unwrap();
    let still = c.render_frame(1.0).unwrap();
    let row = |img: &[[u8; 4]], x: usize| img[8 * 64 + x];

    for d in 0..32 {
        let l = row(&blurred, 31 - d);
        let r = row(&blurred, 32 + d);
        for ch in 0..4 {
            assert!(
                (i16::from(l[ch]) - i16::from(r[ch])).abs() <= 1,
                "d={d} l={l:?} r={r:?}"
            );
        }
    }
    // Bounded: the swept extent is [27.75, 36.25]; columns outside it stay pure background.
    for x in (0..=26).chain(37..64) {
        assert_eq!(row(&blurred, x), [0, 0, 0, 255], "x={x}");
    }
    // Smeared: pixels outside the still square become partially lit; the core stays fully lit.
    assert_eq!(row(&still, 28), [0, 0, 0, 255]);
    let smear = row(&blurred, 28);
    assert!(smear[0] > 0 && smear[0] < 240, "{smear:?}");
    assert_eq!(row(&blurred, 31), row(&still, 31));
    assert_eq!(row(&blurred, 32), row(&still, 32));
    // Monotonic falloff from the core outward.
    for x in 32..37 {
        assert!(row(&blurred, x)[0] >= row(&blurred, x + 1)[0], "x={x}");
    }
}

#[test]
fn invalid_shutter_configs_are_rejected() {
    for (angle, phase, samples, fps) in [
        (0.0, 0.0, 4, 24.0),
        (-10.0, 0.0, 4, 24.0),
        (361.0, 0.0, 4, 24.0),
        (f64::NAN, 0.0, 4, 24.0),
        (180.0, 361.0, 4, 24.0),
        (180.0, f64::INFINITY, 4, 24.0),
        (180.0, 0.0, 0, 24.0),
        (180.0, 0.0, 33, 24.0),
        (180.0, 0.0, 4, 0.0),
        (180.0, 0.0, 4, f64::NAN),
    ] {
        assert!(
            matches!(
                ShutterConfig::new(angle, phase, samples, fps),
                Err(SceneError::InvalidParameter(_))
            ),
            "{angle} {phase} {samples} {fps}"
        );
        let raw = ShutterConfig {
            shutter_angle_deg: angle,
            shutter_phase_deg: phase,
            samples,
            fps,
        };
        assert!(shutter_sample_times(0.0, raw).is_err());
        let mut c = comp(8, 8);
        c.add_layer(rect_layer(0, 4.0, 4.0, 2.0, 2.0, None))
            .unwrap();
        assert!(c.render_frame_motion_blur(0.0, raw).is_err());
        assert!(
            c.render_overlay_motion_blur_premultiplied(0.0, raw)
                .is_err()
        );
        let mut f = gray_frame(8, 8);
        let before = f.clone();
        assert!(
            c.composite_motion_blur_over_video_frame(0.0, raw, &mut f)
                .is_err()
        );
        assert_eq!(f, before);
    }
    let ok = ShutterConfig::new(360.0, -360.0, 32, 24.0).unwrap();
    assert!(shutter_sample_times(f64::NAN, ok).is_err());
    assert!(ShutterConfig::new(360.0, 360.0, 1, 1e-3).is_ok());
}
