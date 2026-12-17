use std::f64::consts::PI;

use color::ColorPipelineSpec;
use color::ocio::WorkingSpace;
use compositor::{
    BezierVertex, ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, Homography, ImageError,
    ImageRgba, MAX_MASK_DIM, MaskMode, MergeMode, PlanarQuad, PlanarTrackParams, RotoContour,
    RotoMask, apply_mask, rasterize_roto_mask, track_planar_homography,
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

fn brute_force_reference_pixel(
    poly: &[[f64; 2]],
    x: usize,
    y: usize,
    feather: f32,
    invert: bool,
    opacity: f32,
) -> f32 {
    let hw = (0.5 * f64::from(feather)).max(0.5);
    let inv_2hw = 1.0 / (2.0 * hw);
    let px = x as f64;
    let py = y as f64;
    let mut min_d2 = f64::INFINITY;
    let mut winding = 0_i32;
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let ex = b[0] - a[0];
        let ey = b[1] - a[1];
        let len_sq = ex * ex + ey * ey;
        if len_sq <= 1e-24 {
            continue;
        }
        let rx = px - a[0];
        let ry = py - a[1];
        let t = ((rx * ex + ry * ey) / len_sq).clamp(0.0, 1.0);
        let dx = rx - t * ex;
        let dy = ry - t * ey;
        min_d2 = min_d2.min(dx * dx + dy * dy);
        if a[1] <= py {
            if b[1] > py && (ex * ry - rx * ey) > 0.0 {
                winding += 1;
            }
        } else if b[1] <= py && (ex * ry - rx * ey) < 0.0 {
            winding -= 1;
        }
    }
    let dist = min_d2.sqrt();
    let sd = if winding != 0 { -dist } else { dist };
    let u = ((hw - sd) * inv_2hw).clamp(0.0, 1.0);
    let cov = (u * u * (3.0 - 2.0 * u)) as f32;
    let matte = if invert { 1.0 - cov } else { cov };
    (matte * opacity).clamp(0.0, 1.0)
}

fn brute_force_reference_matte(
    poly: &[[f64; 2]],
    width: usize,
    height: usize,
    feather: f32,
    invert: bool,
    opacity: f32,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            out.push(brute_force_reference_pixel(
                poly, x, y, feather, invert, opacity,
            ));
        }
    }
    out
}

#[test]
fn scanline_rasterizer_matches_brute_force_sdf_and_enclosing_viewport() {
    let (w, h) = (64, 48);

    // 1. Concave feathered polygon with non-integer coordinates.
    let concave = RotoContour::polygon(vec![
        [7.3, 6.2],
        [54.8, 9.1],
        [49.2, 24.4],
        [28.5, 21.0],
        [31.7, 40.6],
        [9.4, 37.8],
    ]);
    let mask_poly = RotoMask::new(concave.clone())
        .with_feather(7.0)
        .with_opacity(0.85);
    let actual = mask_poly.rasterize_matte(w, h).unwrap();
    let expected =
        brute_force_reference_matte(&concave.flatten(0.025).unwrap(), w, h, 7.0, false, 0.85);
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            e.to_bits(),
            "concave polygon bit-mismatch at pixel {i}: bvh={a} vs ref={e}"
        );
    }

    // 2. Inverted warped cubic-Bezier contour extending partially outside the viewport.
    let circle = RotoContour::circle_bezier(48.0, 32.0, 26.0);
    let warp = Homography::from_quad_correspondences(
        [[10.0, 10.0], [50.0, 10.0], [50.0, 40.0], [10.0, 40.0]],
        [[14.0, 8.0], [58.0, 12.0], [52.0, 44.0], [12.0, 38.0]],
    )
    .unwrap();
    let mask_bez = RotoMask::new(circle.clone())
        .with_feather(5.0)
        .with_invert(true)
        .with_homography(warp);
    let actual_bez = mask_bez.rasterize_matte(w, h).unwrap();
    let warped_poly: Vec<[f64; 2]> = circle
        .flatten(0.025)
        .unwrap()
        .into_iter()
        .map(|p| warp.transform_point(p[0], p[1]).unwrap())
        .collect();
    let expected_bez = brute_force_reference_matte(&warped_poly, w, h, 5.0, true, 1.0);
    for (i, (&a, &e)) in actual_bez.iter().zip(expected_bez.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            e.to_bits(),
            "warped bezier bit-mismatch at pixel {i}: bvh={a} vs ref={e}"
        );
    }

    // 3. Polygon completely enclosing the entire viewport must yield solid 1.0 everywhere.
    let enclosing =
        RotoMask::new(RotoContour::rectangle(-50.0, -50.0, 200.0, 200.0)).with_feather(6.0);
    let enclosing_matte = enclosing.rasterize_matte(w, h).unwrap();
    assert!(
        enclosing_matte.iter().all(|&v| v == 1.0),
        "viewport-enclosing mask must be solid 1.0 everywhere"
    );
}

#[test]
fn large_feather_in_range_masks_render_and_bit_match_reference() {
    // 1. Radius-200 Bezier circle with documented max feather (512 px -> hw=256) at 1080p.
    //    Flattens to 256 edges; must succeed and bit-match brute-force SDF.
    let circle_200 = RotoContour::circle_bezier(960.0, 540.0, 200.0);
    let poly_200 = circle_200.flatten(0.025).unwrap();
    assert_eq!(poly_200.len(), 256);
    let mask_200 = RotoMask::new(circle_200).with_feather(512.0);
    let matte_200 = mask_200
        .rasterize_matte(1920, 1080)
        .expect("radius-200 circle with max feather 512 at 1080p must render");
    assert_eq!(matte_200.len(), 1920 * 1080);

    // Check key radial properties + bit-exactness across dense windows & full-frame grid.
    assert!((matte_200[540 * 1920 + 1160] - 0.5).abs() < 1e-3);
    assert_eq!(matte_200[540 * 1920 + 1420], 0.0);
    assert!(matte_200[540 * 1920 + 960] > 0.95);
    for &(x0, y0, x1, y1) in &[
        (944, 524, 976, 556),   // center medial-axis region
        (1144, 524, 1176, 556), // boundary crossing
        (1400, 524, 1432, 556), // outer feather cutoff
        (1090, 670, 1114, 694), // 45-degree diagonal band
    ] {
        for y in y0..y1 {
            for x in x0..x1 {
                let actual = matte_200[y * 1920 + x];
                let expected = brute_force_reference_pixel(&poly_200, x, y, 512.0, false, 1.0);
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "1080p r=200 feather=512 bit-mismatch at ({x},{y}): {actual} vs {expected}"
                );
            }
        }
    }
    for y in (0..1080).step_by(43) {
        for x in (0..1920).step_by(47) {
            let actual = matte_200[y * 1920 + x];
            let expected = brute_force_reference_pixel(&poly_200, x, y, 512.0, false, 1.0);
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "1080p r=200 feather=512 grid bit-mismatch at ({x},{y}): {actual} vs {expected}"
            );
        }
    }

    // 2. Full-canvas exhaustive bit-exact check on a 256-edge r=200 circle at max feather 512.
    let small_circle_200 = RotoContour::circle_bezier(64.0, 64.0, 200.0);
    let small_poly_200 = small_circle_200.flatten(0.025).unwrap();
    let small_actual = RotoMask::new(small_circle_200)
        .with_feather(512.0)
        .rasterize_matte(96, 96)
        .expect("r=200 feather=512 on 96x96 must render");
    let small_expected = brute_force_reference_matte(&small_poly_200, 96, 96, 512.0, false, 1.0);
    for (i, (&a, &e)) in small_actual.iter().zip(small_expected.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            e.to_bits(),
            "exhaustive r=200 feather=512 bit-mismatch at pixel {i}: {a} vs {e}"
        );
    }

    // 3. Radius-1000 Bezier soft vignette with feather 400 at 1080p (512 flattened edges).
    let vignette = RotoContour::circle_bezier(960.0, 540.0, 1000.0);
    let poly_vig = vignette.flatten(0.025).unwrap();
    assert_eq!(poly_vig.len(), 512);
    let matte_vig = RotoMask::new(vignette)
        .with_feather(400.0)
        .rasterize_matte(1920, 1080)
        .expect("radius-1000 vignette with feather 400 at 1080p must render");
    assert_eq!(matte_vig[540 * 1920 + 960], 1.0);
    for y in (0..1080).step_by(41) {
        for x in (0..1920).step_by(53) {
            let actual = matte_vig[y * 1920 + x];
            let expected = brute_force_reference_pixel(&poly_vig, x, y, 400.0, false, 1.0);
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "1080p r=1000 feather=400 vignette bit-mismatch at ({x},{y}): {actual} vs {expected}"
            );
        }
    }

    // 4. 8K-width mask (MAX_MASK_DIM = 8192) at max feather 512 renders cleanly.
    let wide_8k =
        RotoMask::new(RotoContour::rectangle(1000.0, 8.0, 6000.0, 16.0)).with_feather(512.0);
    let matte_8k = wide_8k
        .rasterize_matte(MAX_MASK_DIM, 32)
        .expect("8K-width mask at max feather must render");
    assert_eq!(matte_8k.len(), MAX_MASK_DIM * 32);
    assert!(matte_8k[16 * MAX_MASK_DIM + 4000] > 0.5);
}

#[test]
fn full_8k_large_feather_bezier_circle_and_spline_bit_match_reference() {
    let dim = MAX_MASK_DIM;
    assert_eq!(dim, 8_192);

    // 1. Full-frame 8K (8192x8192) Bezier circle (r=3800, 1024 flattened edges) at MAX_FEATHER_PX=512.
    {
        let circle_8k = RotoContour::circle_bezier(4096.0, 4096.0, 3800.0);
        let poly_8k = circle_8k.flatten(0.025).unwrap();
        assert_eq!(poly_8k.len(), 1_024);
        let matte = RotoMask::new(circle_8k)
            .with_feather(512.0)
            .rasterize_matte(dim, dim)
            .expect("full 8K r=3800 Bezier circle at max feather 512 must render");
        assert_eq!(matte.len(), dim * dim);
        assert_eq!(matte[4096 * dim + 4096], 1.0);
        assert!((matte[4096 * dim + (4096 + 3800)] - 0.5).abs() < 1e-3);
        assert_eq!(matte[0], 0.0);

        // Dense sample windows (boundary, inner/outer feather cutoff, 45-degree diagonal) + full-frame grid.
        for &(x0, y0, x1, y1) in &[
            (7888, 4088, 7904, 4104), // right boundary crossing
            (7632, 4088, 7648, 4104), // inner feather edge (r ~= 3544)
            (8144, 4088, 8160, 4104), // outer feather edge (r ~= 4056)
            (6776, 6776, 6792, 6792), // 45-degree diagonal boundary (4096 + 3800/sqrt(2) ~= 6783)
        ] {
            for y in y0..y1 {
                for x in x0..x1 {
                    let actual = matte[y * dim + x];
                    let expected = brute_force_reference_pixel(&poly_8k, x, y, 512.0, false, 1.0);
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "8K r=3800 feather=512 window bit-mismatch at ({x},{y}): {actual} vs {expected}"
                    );
                }
            }
        }
        for y in (0..dim).step_by(257) {
            for x in (0..dim).step_by(251) {
                let actual = matte[y * dim + x];
                let expected = brute_force_reference_pixel(&poly_8k, x, y, 512.0, false, 1.0);
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "8K r=3800 feather=512 grid bit-mismatch at ({x},{y}): {actual} vs {expected}"
                );
            }
        }
    }

    // 2. Full-frame 8K (8192x8192) high-perimeter smooth cubic-Bezier wavy spline (> 45k px
    //    perimeter, feather-band covering > 20M pixels) at MAX_FEATHER_PX = 512.
    {
        let lobes = 16_usize;
        let anchors = lobes * 2;
        let mut verts = Vec::with_capacity(anchors);
        for i in 0..anchors {
            let theta = (i as f64) * 2.0 * PI / (anchors as f64);
            let r = if i % 2 == 0 { 3_750.0 } else { 2_250.0 };
            let px = 4096.0 + r * theta.cos();
            let py = 4096.0 + r * theta.sin();
            let tangent_len = 220.0;
            let tx = -theta.sin() * tangent_len;
            let ty = theta.cos() * tangent_len;
            verts.push(BezierVertex::symmetric([px, py], [tx, ty]));
        }
        let spline = RotoContour::cubic_bezier(verts);
        let poly = spline.flatten(0.025).unwrap();
        let mut perimeter = 0.0_f64;
        for i in 0..poly.len() {
            let a = poly[i];
            let b = poly[(i + 1) % poly.len()];
            perimeter += ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
        }
        assert!(
            perimeter > 45_000.0,
            "expected high-perimeter 8K spline (> 45k px), got {perimeter:.1}"
        );

        let matte = RotoMask::new(spline)
            .with_feather(512.0)
            .rasterize_matte(dim, dim)
            .expect("full 8K high-perimeter wavy spline at max feather 512 must render");
        assert_eq!(matte.len(), dim * dim);
        assert_eq!(matte[4096 * dim + 4096], 1.0);
        assert_eq!(matte[0], 0.0);

        for y in (0..dim).step_by(263) {
            for x in (0..dim).step_by(257) {
                let actual = matte[y * dim + x];
                let expected = brute_force_reference_pixel(&poly, x, y, 512.0, false, 1.0);
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "8K wavy spline feather=512 bit-mismatch at ({x},{y}): {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn hostile_contours_work_budget_dims_and_degenerate_homography_rejected_quickly() {
    // 1. Hostile 2-vertex cubic Bezier with 1e6 px handle forcing max subdivision depth -> fail closed!
    let huge_handle = RotoContour::cubic_bezier(vec![
        BezierVertex::smooth([10.0, 10.0], [10.0, 10.0], [1.0e6, 1.0e6]),
        BezierVertex::smooth([50.0, 50.0], [-1.0e6, 1.0e6], [50.0, 50.0]),
    ]);
    assert_eq!(
        huge_handle.flatten(0.025),
        Err(ImageError::WorkBudgetExceeded)
    );
    assert_eq!(
        RotoMask::new(huge_handle).rasterize_matte(64, 64),
        Err(ImageError::WorkBudgetExceeded)
    );

    // 2. Hostile multi-vertex cubic Bezier exceeding MAX_FLATTENED_POINTS -> fail closed!
    let mut many_verts = Vec::with_capacity(64);
    for i in 0..64 {
        let x = 10.0 + (i as f64) * 2.0;
        let y = if i % 2 == 0 { 10.0 } else { 50.0 };
        many_verts.push(BezierVertex::smooth(
            [x, y],
            [x - 50_000.0, y + 50_000.0],
            [x + 50_000.0, y - 50_000.0],
        ));
    }
    let flatten_bomb = RotoContour::cubic_bezier(many_verts);
    assert_eq!(
        flatten_bomb.flatten(0.025),
        Err(ImageError::WorkBudgetExceeded)
    );
    assert_eq!(
        RotoMask::new(flatten_bomb).rasterize_matte(64, 64),
        Err(ImageError::WorkBudgetExceeded)
    );

    // 3. Hostile overflow-inducing finite handles (1e200) -> malformed InvalidValue (distinct from budget).
    let overflow_bezier = RotoContour::cubic_bezier(vec![
        BezierVertex::smooth([0.0, 0.0], [0.0, 0.0], [1.0e200, 1.0e200]),
        BezierVertex::smooth([10.0, 10.0], [1.0e200, -1.0e200], [10.0, 10.0]),
    ]);
    assert_eq!(
        overflow_bezier.flatten(0.025),
        Err(ImageError::InvalidValue)
    );

    // 4a. Hostile scanline-winding bomb: 8,000 full-height zigzag edges on 4K canvas.
    let mut zigzag = Vec::with_capacity(8_000);
    for i in 0..4_000 {
        let x0 = (i as f64) * 1.0;
        let x1 = x0 + 0.5;
        zigzag.push([x0, 0.0]);
        zigzag.push([x1, 4_095.0]);
    }
    let work_bomb = RotoMask::new(RotoContour::polygon(zigzag)).with_feather(512.0);
    assert_eq!(
        work_bomb.rasterize_matte(4_096, 4_096),
        Err(ImageError::WorkBudgetExceeded)
    );

    // 4b. Hostile BVH distance-query bomb: 16,000 overlapping short edges stacked in one spot
    //     (low winding cost, but every pixel in the feather zone hits all 16,000 edges).
    let mut edge_pile = Vec::with_capacity(16_000);
    for i in 0..8_000 {
        let jitter = (i as f64) * 1e-6;
        edge_pile.push([250.0 + jitter, 250.0]);
        edge_pile.push([260.0 + jitter, 252.0]);
    }
    let pile_bomb = RotoMask::new(RotoContour::polygon(edge_pile)).with_feather(512.0);
    assert_eq!(
        pile_bomb.rasterize_matte(512, 512),
        Err(ImageError::WorkBudgetExceeded)
    );

    // 5. Per-image dimension cap aligned with CompositorConfig max_dim ceiling (8192).
    let simple = RotoMask::new(RotoContour::rectangle(10.0, 10.0, 20.0, 20.0));
    assert_eq!(
        simple.rasterize_matte(MAX_MASK_DIM + 1, 16),
        Err(ImageError::InvalidDimensions)
    );
    assert_eq!(
        simple.rasterize_matte(16_384, 16_384),
        Err(ImageError::InvalidDimensions)
    );

    // 6. Invertible projective homography mapping a finite contour vertex onto the vanishing line (w == 0)
    //    or to overflowed coordinates (> 1e12) must return InvalidValue, never a NaN matte.
    let vanishing_h = Homography {
        m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-0.05, 0.0, 1.0]],
    };
    assert!(vanishing_h.inverse().is_some());
    let vanishing_mask =
        RotoMask::new(RotoContour::rectangle(10.0, 10.0, 10.0, 10.0)).with_homography(vanishing_h);
    assert_eq!(
        vanishing_mask.rasterize_matte(64, 64),
        Err(ImageError::InvalidValue)
    );
    assert_eq!(
        vanishing_mask.rasterize_rgba(64, 64),
        Err(ImageError::InvalidValue)
    );

    // Near-vanishing w = 1e-11 with huge scale -> finite transformed point ~1e15 > MAX_ABS_COORD.
    let overflow_h = Homography {
        m: [
            [1.0e5, 0.0, 0.0],
            [0.0, 1.0e5, 0.0],
            [-0.05, 0.0, 1.0 + 1.0e-11],
        ],
    };
    assert!(overflow_h.inverse().is_some());
    let overflow_mask =
        RotoMask::new(RotoContour::rectangle(10.0, 10.0, 10.0, 10.0)).with_homography(overflow_h);
    assert_eq!(
        overflow_mask.rasterize_matte(64, 64),
        Err(ImageError::InvalidValue)
    );
}
