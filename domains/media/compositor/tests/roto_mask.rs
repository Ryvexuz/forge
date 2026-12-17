use std::f64::consts::PI;

use color::ColorPipelineSpec;
use color::ocio::WorkingSpace;
use compositor::{
    BezierVertex, ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, Homography, ImageError,
    ImageRgba, MaskMode, MergeMode, PlanarQuad, PlanarTrackParams, RotoContour, RotoMask,
    apply_mask, rasterize_roto_mask, track_planar_homography,
};

fn polygon_shoelace_area(pts: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0_f64;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum.abs()
}

fn assert_area_within_pct(measured: f64, analytical: f64, max_pct: f64, label: &str) {
    let rel_pct = ((measured - analytical).abs() / analytical) * 100.0;
    assert!(
        rel_pct < max_pct,
        "{label}: rasterized area {measured:.4} vs analytical {analytical:.4} (error {rel_pct:.4}% >= {max_pct}%)"
    );
}

#[test]
fn polygon_and_bezier_area_matches_analytical_geometry() {
    let (w, h) = (160, 160);

    // 1. Axis-aligned rectangle (both CW and CCW winding must match identically).
    let rect_ccw = RotoMask::new(RotoContour::rectangle(20.0, 30.0, 60.0, 40.0));
    let rect_cw = RotoMask::new(RotoContour::polygon(vec![
        [20.0, 30.0],
        [20.0, 70.0],
        [80.0, 70.0],
        [80.0, 30.0],
    ]));
    let m_ccw = rect_ccw.rasterize_matte(w, h).unwrap();
    let m_cw = rect_cw.rasterize_matte(w, h).unwrap();
    assert_eq!(m_ccw, m_cw, "winding order must not alter matte");
    assert_area_within_pct(rect_ccw.matte_area(w, h).unwrap(), 60.0 * 40.0, 0.5, "rect");

    // 2. Concave L-shaped polygon: 60x60 minus 30x30 = 2700 px^2.
    let l_pts = vec![
        [20.0, 20.0],
        [80.0, 20.0],
        [80.0, 50.0],
        [50.0, 50.0],
        [50.0, 80.0],
        [20.0, 80.0],
    ];
    let l_analytical = polygon_shoelace_area(&l_pts);
    assert!((l_analytical - 2700.0).abs() < 1e-9);
    let l_mask = RotoMask::new(RotoContour::polygon(l_pts));
    let l_rgba = l_mask.rasterize_rgba(w, h).unwrap();
    assert_area_within_pct(
        l_mask.matte_area(w, h).unwrap(),
        l_analytical,
        0.5,
        "concave L",
    );
    // Concave cutout interior must be strictly outside (0.0), solid interior strictly inside (1.0).
    assert_eq!(l_rgba.get(65, 65)[3], 0.0);
    assert_eq!(l_rgba.get(35, 35)[3], 1.0);

    // 3. Oblique triangle.
    let tri_pts = vec![[22.3, 25.7], [131.4, 41.2], [63.8, 128.5]];
    let tri_area = polygon_shoelace_area(&tri_pts);
    let tri_mask = RotoMask::new(RotoContour::polygon(tri_pts));
    assert_area_within_pct(
        tri_mask.matte_area(w, h).unwrap(),
        tri_area,
        0.5,
        "triangle",
    );

    // 4. Cubic-Bezier circle (radius 36 px -> pi * 36^2).
    let r = 36.0;
    let circle = RotoMask::new(RotoContour::circle_bezier(80.0, 80.0, r));
    assert_area_within_pct(
        circle.matte_area(w, h).unwrap(),
        PI * r * r,
        0.5,
        "bezier circle",
    );

    // 5. Cubic-Bezier ellipse (rx = 48, ry = 26 -> pi * 48 * 26).
    let ellipse = RotoMask::new(RotoContour::ellipse_bezier(80.0, 80.0, 48.0, 26.0));
    assert_area_within_pct(
        ellipse.matte_area(w, h).unwrap(),
        PI * 48.0 * 26.0,
        0.5,
        "bezier ellipse",
    );

    // 6. Custom asymmetric cubic-Bezier contour vs fine-flattened shoelace area.
    let custom = RotoContour::cubic_bezier(vec![
        BezierVertex::symmetric([80.0, 25.0], [28.0, 0.0]),
        BezierVertex::smooth([130.0, 80.0], [130.0, 50.0], [122.0, 118.0]),
        BezierVertex::symmetric([80.0, 132.0], [-22.0, 4.0]),
        BezierVertex::smooth([34.0, 76.0], [36.0, 108.0], [42.0, 42.0]),
    ]);
    let exact_custom = polygon_shoelace_area(&custom.flatten(1e-4).unwrap());
    let custom_mask = RotoMask::new(custom);
    assert_area_within_pct(
        custom_mask.matte_area(w, h).unwrap(),
        exact_custom,
        0.5,
        "custom cubic bezier",
    );
}

#[test]
fn feather_falloff_monotonic_invert_complement_and_opacity() {
    let (w, h) = (128, 128);
    let base = RotoMask::new(RotoContour::circle_bezier(64.0, 64.0, 24.0)).with_feather(12.0);
    let matte = base.rasterize_matte(w, h).unwrap();

    // 1. Monotonic radial feather falloff from center (r=0) outward (r=48).
    let mut prev = 1.0_f32;
    for dx in 0..=48 {
        let v = matte[64 * w + (64 + dx)];
        assert!(
            v <= prev + 1e-6,
            "feather must be monotonically non-increasing: r={dx} had {v} > prev {prev}"
        );
        prev = v;
    }
    // Deep interior == 1.0, exact boundary (r=24) ~= 0.5, strict decrease inside feather band, exterior == 0.0.
    assert_eq!(matte[64 * w + 64], 1.0);
    assert_eq!(matte[64 * w + (64 + 17)], 1.0);
    assert!((matte[64 * w + (64 + 24)] - 0.5).abs() < 1e-3);
    assert!(matte[64 * w + (64 + 20)] > matte[64 * w + (64 + 24)]);
    assert!(matte[64 * w + (64 + 24)] > matte[64 * w + (64 + 28)]);
    assert_eq!(matte[64 * w + (64 + 31)], 0.0);

    // 2. Invert complement: m + inv(m) == 1.0 across every pixel for both polygon & Bezier, feathered & unfeathered.
    let masks = [
        RotoMask::new(RotoContour::rectangle(20.0, 20.0, 50.0, 40.0)),
        RotoMask::new(RotoContour::rectangle(20.0, 20.0, 50.0, 40.0)).with_feather(8.0),
        RotoMask::new(RotoContour::circle_bezier(64.0, 64.0, 24.0)),
        base.clone(),
    ];
    for m in masks {
        let a = m.rasterize_matte(w, h).unwrap();
        let b = m.clone().with_invert(true).rasterize_matte(w, h).unwrap();
        for (i, (&va, &vb)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(
                va + vb,
                1.0_f32,
                "invert complement failed at pixel {i}: {va} + {vb} != 1.0"
            );
        }
    }

    // 3. Opacity scaling.
    let half = base
        .clone()
        .with_opacity(0.4)
        .rasterize_matte(w, h)
        .unwrap();
    for (i, (&full, &scaled)) in matte.iter().zip(half.iter()).enumerate() {
        assert!(
            (scaled - full * 0.4).abs() < 1e-6,
            "opacity scaling mismatch at {i}: {scaled} vs {}",
            full * 0.4
        );
    }
    let zero = base.with_opacity(0.0).rasterize_matte(w, h).unwrap();
    assert!(zero.iter().all(|&v| v == 0.0));

    // 4. Validation rejections (no panics).
    assert_eq!(
        RotoMask::new(RotoContour::polygon(vec![[0.0, 0.0], [10.0, 0.0]])).validate(),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        RotoMask::new(RotoContour::cubic_bezier(vec![BezierVertex::corner(
            1.0, 2.0
        )]))
        .validate(),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        RotoMask::new(RotoContour::rectangle(0.0, 0.0, 10.0, 10.0))
            .with_feather(-0.1)
            .validate(),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        RotoMask::new(RotoContour::rectangle(0.0, 0.0, 10.0, 10.0))
            .with_opacity(1.2)
            .validate(),
        Err(ImageError::InvalidValue)
    );
    let singular = Homography {
        m: [[1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
    };
    assert_eq!(
        RotoMask::new(RotoContour::rectangle(0.0, 0.0, 10.0, 10.0))
            .with_homography(singular)
            .validate(),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        rasterize_roto_mask(
            0,
            16,
            &RotoMask::new(RotoContour::circle_bezier(8.0, 8.0, 4.0))
        ),
        Err(ImageError::InvalidDimensions)
    );
}

fn textured_subject_color(u: f64, v: f64) -> [f32; 4] {
    // Rich warm non-green multi-frequency texture for accurate planar tracking & clean green-screen key.
    let cx = u - 64.0;
    let cy = v - 64.0;
    let w1 = (0.23 * cx + 0.09 * cy).cos() * (0.21 * cy - 0.07 * cx).sin();
    let w2 = 0.5 * (0.41 * cx - 0.17 * cy).sin() * (0.33 * cy + 0.13 * cx).cos();
    let b1 = 0.25 * (-(((u - 52.0).powi(2) + (v - 54.0).powi(2)) / 36.0)).exp();
    let b2 = -0.20 * (-(((u - 74.0).powi(2) + (v - 72.0).powi(2)) / 42.0)).exp();
    let r = (0.62 + 0.22 * w1 + 0.12 * w2 + b1 + b2).clamp(0.20, 0.96) as f32;
    let g = (0.24 + 0.10 * w1 - 0.06 * w2 + 0.4 * b1).clamp(0.06, 0.42) as f32;
    let b = (0.32 - 0.14 * w1 + 0.10 * w2 - 0.4 * b2).clamp(0.08, 0.65) as f32;
    [r, g, b, 1.0]
}

fn render_greenscreen_frame(
    w: usize,
    h: usize,
    inv_h: Option<&Homography>,
    include_distractor_rig: bool,
) -> ImageRgba {
    let green = [0.05_f32, 0.85, 0.12, 1.0];
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let [sx, sy] = match inv_h {
                Some(ih) => ih
                    .transform_point(x as f64, y as f64)
                    .unwrap_or([-1e9, -1e9]),
                None => [x as f64, y as f64],
            };
            // Subject occupies disk radius 24 around (64, 64) in frame-0 coordinates.
            let dx = sx - 64.0;
            let dy = sy - 64.0;
            let px = if dx * dx + dy * dy <= 24.0 * 24.0 {
                textured_subject_color(sx, sy)
            } else if include_distractor_rig && (10..26).contains(&x) && (10..26).contains(&y) {
                // Non-green studio lighting rig in top-left corner that chroma key alone keeps,
                // proving RotoMask garbage matte cleanly removes it.
                [0.90, 0.15, 0.15, 1.0]
            } else {
                green
            };
            pixels.push(px);
        }
    }
    ImageRgba::from_pixels(w, h, 4096, pixels).unwrap()
}

#[test]
fn homography_tracked_mask_follows_moving_greenscreen_patch_through_key_ocio_merge() {
    let (w, h) = (160, 160);
    // Planar quad strictly inside the textured subject patch so ICLK tracks clean subject texture.
    let track_quad = PlanarQuad {
        corners: [[48.0, 48.0], [80.0, 48.0], [80.0, 80.0], [48.0, 80.0]],
    };
    // Genuine projective motion (translation + rotation + scale + perspective keystone).
    let true_dst = [[60.8, 56.4], [94.2, 60.1], [91.1, 93.6], [58.5, 88.2]];
    let h_true = Homography::from_quad_correspondences(track_quad.corners, true_dst).unwrap();
    assert!(
        h_true.m[2][0].abs() > 1e-5 || h_true.m[2][1].abs() > 1e-5,
        "warp must be genuinely projective"
    );
    let h_true_inv = h_true.inverse().unwrap();

    let f0 = render_greenscreen_frame(w, h, None, true);
    let f1 = render_greenscreen_frame(w, h, Some(&h_true_inv), true);

    // Track the moving patch without initial homography hint.
    let track = track_planar_homography(&f0, &f1, track_quad, &PlanarTrackParams::default())
        .expect("planar tracker must track moving green-screen subject");
    assert!(
        track.ncc_score > 0.98,
        "expected high NCC, got {}",
        track.ncc_score
    );

    // Frame-0 Bezier roto mask tightly enclosing the subject (radius 26 with 3 px soft feather).
    let mask_f0 = RotoMask::new(RotoContour::circle_bezier(64.0, 64.0, 26.0)).with_feather(3.0);
    let tracked_mask = mask_f0.clone().with_homography(track.homography);
    let true_mask = mask_f0.with_homography(h_true);

    let tracked_centroid = tracked_mask
        .matte_centroid(w, h)
        .unwrap()
        .expect("non-empty tracked mask");
    let true_centroid = true_mask
        .matte_centroid(w, h)
        .unwrap()
        .expect("non-empty ground-truth mask");
    let centroid_err = ((tracked_centroid[0] - true_centroid[0]).powi(2)
        + (tracked_centroid[1] - true_centroid[1]).powi(2))
    .sqrt();
    assert!(
        centroid_err < 0.5,
        "tracked roto mask centroid error {centroid_err:.4} px >= 0.5 px (tracked={tracked_centroid:?}, true={true_centroid:?})"
    );

    // Build full compositing graph:
    //   f1 -> ChromaKey -> ApplyMask(tracked RotoMask) -> ColorGrade -> Merge(bg, fg) -> OCIO ACES display
    let bg = ImageRgba::filled(w, h, 4096, [0.12, 0.22, 0.48, 1.0]).unwrap();
    let mut graph = CompGraph::new(32);
    let bg_id = graph.add_node(CompOp::Source(bg.clone())).unwrap();
    let fg_id = graph.add_node(CompOp::Source(f1)).unwrap();
    let roto_id = graph
        .add_node(CompOp::RotoMask {
            width: w,
            height: h,
            mask: tracked_mask.clone(),
        })
        .unwrap();
    let key_id = graph
        .add_node(CompOp::ChromaKey {
            input: fg_id,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let masked_id = graph
        .add_node(CompOp::ApplyMask {
            input: key_id,
            mask: roto_id,
            mode: MaskMode::Multiply,
            invert: false,
            mix: 1.0,
        })
        .unwrap();
    let grade_id = graph
        .add_node(CompOp::ColorGrade {
            input: masked_id,
            grade: ColorWheelsGrade {
                gain: [1.15, 1.0, 0.92],
                saturation: 1.1,
                exposure_stops: 0.2,
                ..ColorWheelsGrade::default()
            },
        })
        .unwrap();
    let merge_id = graph
        .add_node(CompOp::Merge {
            bg: bg_id,
            fg: grade_id,
            mode: MergeMode::Over,
            mix: 1.0,
        })
        .unwrap();
    let ocio_spec = ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb);
    let ocio_id = graph
        .add_node(CompOp::OcioTransform {
            input: merge_id,
            spec: ocio_spec.clone(),
        })
        .unwrap();

    let linear_comp = graph.eval(merge_id).unwrap();
    let graded_display = graph.eval(ocio_id).unwrap();
    assert_eq!(graded_display, graph.eval_fused(ocio_id).unwrap());

    // 1. Distractor red rig at (18, 18) is outside the tracked roto mask -> pure background!
    let rig_px = linear_comp.get(18, 18);
    assert!(
        (rig_px[0] - 0.12).abs() < 1e-5
            && (rig_px[1] - 0.22).abs() < 1e-5
            && (rig_px[2] - 0.48).abs() < 1e-5,
        "roto garbage matte must remove distractor rig outside mask, got {rig_px:?}"
    );

    // 2. Green backdrop far from subject is keyed & masked out -> pure background!
    let bg_px = linear_comp.get(140, 140);
    assert!((bg_px[2] - 0.48).abs() < 1e-5);

    // 3. Center of the moved subject at true_centroid is opaque graded foreground (red-dominant, not blue bg).
    let cx = true_centroid[0].round() as usize;
    let cy = true_centroid[1].round() as usize;
    let subj_px = linear_comp.get(cx, cy);
    assert!(
        subj_px[0] > subj_px[2] && subj_px[0] > 0.3,
        "tracked subject center ({cx},{cy}) must show graded foreground, got {subj_px:?}"
    );
    // OCIO ACES display output is finite, in display range, and reflects the subject vs background contrast.
    let disp_subj = graded_display.get(cx, cy);
    let disp_bg = graded_display.get(18, 18);
    assert!(disp_subj[0] > disp_bg[0] + 0.1);
    assert!(disp_bg[2] > disp_bg[0] + 0.1);

    // 4. ApplyMask modes (Replace, Holdout, invert, mix) preserve HDR RGB > 1.0 cleanly.
    let hdr_in = ImageRgba::filled(8, 8, 64, [2.5, 1.5, 0.5, 0.8]).unwrap();
    let half_mask = ImageRgba::filled(8, 8, 64, [0.5, 0.5, 0.5, 0.5]).unwrap();
    let m_mul = apply_mask(&hdr_in, &half_mask, MaskMode::Multiply, false, 1.0).unwrap();
    assert!((m_mul.get(0, 0)[0] - 2.5).abs() < 1e-6);
    assert!((m_mul.get(0, 0)[3] - 0.4).abs() < 1e-6);
    let m_rep = apply_mask(&hdr_in, &half_mask, MaskMode::Replace, false, 1.0).unwrap();
    assert!((m_rep.get(0, 0)[3] - 0.5).abs() < 1e-6);
    let m_hold = apply_mask(&hdr_in, &half_mask, MaskMode::Holdout, false, 1.0).unwrap();
    assert!((m_hold.get(0, 0)[3] - 0.4).abs() < 1e-6);
    let m_mix0 = apply_mask(&hdr_in, &half_mask, MaskMode::Replace, true, 0.0).unwrap();
    assert!((m_mix0.get(0, 0)[3] - 0.8).abs() < 1e-6);

    // 5. Updating RotoMask via set_op invalidates downstream cached nodes cleanly.
    let evals_before = graph.eval_count();
    let _ = graph.eval(ocio_id).unwrap();
    assert_eq!(
        graph.eval_count(),
        evals_before,
        "cached eval must not recompute"
    );
    graph
        .set_op(
            roto_id,
            CompOp::RotoMask {
                width: w,
                height: h,
                mask: tracked_mask.with_invert(true),
            },
        )
        .unwrap();
    let inverted_comp = graph.eval(merge_id).unwrap();
    assert!(graph.eval_count() > evals_before);
    // Now the distractor rig IS inside the inverted mask, so it shows red instead of blue background!
    assert!(inverted_comp.get(18, 18)[0] > 0.6);
}
