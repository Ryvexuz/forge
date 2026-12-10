use std::path::PathBuf;

use compositor::{
    apply_chroma_key, apply_color_grade, decode_png, encode_png, grade_pixel_scalar,
    track_patch_ncc, ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, CompositorConfig,
    ConfigError, GraphError, ImageError, ImageRgba, TrackBox,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn compositor_inventory_and_rejections() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_dim, 4096);
    assert_eq!(
        CompositorConfig::parse_toml_str("broken"),
        Err(ConfigError::MalformedLine(1))
    );
    assert_eq!(
        ImageRgba::filled(0, 8, cfg.max_dim, [0.0, 0.0, 0.0, 1.0]),
        Err(ImageError::InvalidDimensions)
    );
    assert_eq!(
        ImageRgba::filled(cfg.max_dim + 1, 8, cfg.max_dim, [0.0, 0.0, 0.0, 1.0]),
        Err(ImageError::InvalidDimensions)
    );
}

#[test]
fn chroma_key_and_spill_reference() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (w, h) = (32, 32);
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            if (10..22).contains(&x) && (10..22).contains(&y) {
                // Foreground subject patch carrying green-screen bounce spill (G > avg(R,B))
                px.push([0.55, 0.62, 0.35, 1.0]);
            } else {
                // Screen green backdrop
                px.push([0.05, 0.85, 0.12, 1.0]);
            }
        }
    }
    let plate = ImageRgba::from_pixels(w, h, cfg.max_dim, px).unwrap();
    let keyed = apply_chroma_key(&plate, &ChromaKeyParams::default());

    assert!(keyed.get(2, 2)[3] <= cfg.key_matte_tol as f32, "green backdrop must key to zero alpha");
    assert!((keyed.get(16, 16)[3] - 1.0).abs() <= cfg.key_matte_tol as f32, "foreground must stay opaque");
    assert!(keyed.get(16, 16)[1] < plate.get(16, 16)[1], "spill suppression must reduce excess green");
}

#[test]
fn color_wheels_grade_reference() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let grade = ColorWheelsGrade {
        lift: [0.02, -0.01, 0.0],
        gamma: [1.1, 1.0, 0.9],
        gain: [1.2, 0.95, 0.85],
        saturation: 1.15,
        exposure_stops: 0.25,
    };
    let src = ImageRgba::filled(4, 4, cfg.max_dim, [0.35, 0.45, 0.55, 1.0]).unwrap();
    let out = apply_color_grade(&src, &grade);
    let expected = grade_pixel_scalar([0.35, 0.45, 0.55], &grade);
    for (c, &exp) in expected.iter().enumerate() {
        assert!((out.get(0, 0)[c] - exp).abs() as f64 <= cfg.grade_tol);
    }
}

#[test]
fn planar_patch_tracker_accuracy() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (w, h) = (48, 48);
    let pattern = |x: f64, y: f64| -> [f32; 4] {
        let dx = x - 18.0;
        let dy = y - 18.0;
        let r2 = dx * dx + dy * dy;
        let v = ((-r2 / 14.0).exp() * (0.6 + 0.4 * (0.9 * dx).cos() * (0.8 * dy).sin()) + 0.15) as f32;
        [v.clamp(0.0, 1.0), (v * 0.8).clamp(0.0, 1.0), (v * 0.5).clamp(0.0, 1.0), 1.0]
    };
    let (true_dx, true_dy) = (5.25_f64, -3.5_f64);
    let mut f0_px = Vec::with_capacity(w * h);
    let mut f1_px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            f0_px.push(pattern(x as f64, y as f64));
            f1_px.push(pattern(x as f64 - true_dx, y as f64 - true_dy));
        }
    }
    let f0 = ImageRgba::from_pixels(w, h, cfg.max_dim, f0_px).unwrap();
    let f1 = ImageRgba::from_pixels(w, h, cfg.max_dim, f1_px).unwrap();

    let m = track_patch_ncc(
        &f0,
        &f1,
        TrackBox { x0: 12, y0: 12, width: 13, height: 13 },
        8,
    )
    .unwrap();
    assert!((m.dx - true_dx).abs() <= cfg.track_tol_px, "dx {} vs {}", m.dx, true_dx);
    assert!((m.dy - true_dy).abs() <= cfg.track_tol_px, "dy {} vs {}", m.dy, true_dy);
    assert!(m.score > 0.98);
}

#[test]
fn node_comp_key_grade_track_pipeline() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (w, h) = (32, 32);
    let bg = ImageRgba::filled(w, h, cfg.max_dim, [0.1, 0.2, 0.4, 1.0]).unwrap();
    let mut fg_px = vec![[0.05_f32, 0.85, 0.12, 1.0]; w * h];
    fg_px[16 * w + 16] = [0.8, 0.2, 0.1, 1.0];
    let fg = ImageRgba::from_pixels(w, h, cfg.max_dim, fg_px).unwrap();

    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = graph.add_node(CompOp::Source(fg)).unwrap();
    let key_id = graph.add_node(CompOp::ChromaKey { input: fg_id, params: ChromaKeyParams::default() }).unwrap();
    let grade_id = graph.add_node(CompOp::ColorGrade { input: key_id, grade: ColorWheelsGrade::default() }).unwrap();
    let over_id = graph.add_node(CompOp::TransformOver { bg: bg_id, fg: grade_id, dx: 2.0, dy: 0.0 }).unwrap();

    let img = graph.eval(over_id).unwrap();
    assert_eq!(graph.eval_count(), 5);
    // Re-evaluate uses cache cleanly
    let img2 = graph.eval(over_id).unwrap();
    assert_eq!(img, img2);
    assert_eq!(graph.eval_count(), 5);

    // Tracked patch offset moved [16,16] to [18,16]
    assert!(img.get(18, 16)[0] > 0.6);

    // Cycle detection rejects self/ancestor links
    assert_eq!(
        graph.set_op(bg_id, CompOp::ColorGrade { input: over_id, grade: ColorWheelsGrade::default() }),
        Err(GraphError::CycleDetected)
    );

    let png = encode_png(&img);
    let (pw, ph, decoded) = decode_png(&png).unwrap();
    assert_eq!((pw, ph), (w, h));
    assert_eq!(decoded, img.to_rgba8());
}

#[test]
fn fused_l1_tile_eval_matches_reference_bit_exact_and_catches_errors() {
    let cfg = CompositorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (w, h) = (97, 65); // non-tile-multiple dimensions to exercise partial tiles
    let mut bg_px = Vec::with_capacity(w * h);
    let mut fg_px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            bg_px.push([0.1 + 0.3 * fx, 0.2 + 0.2 * fy, 0.4, 1.0]);
            if (x + y) % 3 == 0 {
                fg_px.push([0.7 * fx, 0.4 * fy, 0.25, 1.0]);
            } else {
                fg_px.push([0.05, 0.85, 0.12, 1.0]);
            }
        }
    }
    let bg = ImageRgba::from_pixels(w, h, cfg.max_dim, bg_px).unwrap();
    let fg = ImageRgba::from_pixels(w, h, cfg.max_dim, fg_px).unwrap();
    let grade1 = ColorWheelsGrade {
        lift: [0.02, -0.01, 0.0],
        gamma: [1.1, 1.0, 0.9],
        gain: [1.15, 0.95, 0.9],
        saturation: 1.15,
        exposure_stops: 0.2,
    };
    let grade2 = ColorWheelsGrade {
        lift: [-0.01, 0.01, 0.02],
        gamma: [0.95, 1.02, 1.0],
        gain: [0.95, 1.05, 1.0],
        saturation: 0.92,
        exposure_stops: -0.1,
    };

    let mut graph = CompGraph::new(cfg.max_nodes);
    let bg_id = graph.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = graph.add_node(CompOp::Source(fg)).unwrap();
    let k1 = graph.add_node(CompOp::ChromaKey { input: fg_id, params: ChromaKeyParams::default() }).unwrap();
    let g1 = graph.add_node(CompOp::ColorGrade { input: k1, grade: grade1 }).unwrap();
    let k2 = graph.add_node(CompOp::ChromaKey { input: g1, params: ChromaKeyParams::default() }).unwrap();
    let g2 = graph.add_node(CompOp::ColorGrade { input: k2, grade: grade2 }).unwrap();
    let over = graph.add_node(CompOp::TransformOver { bg: bg_id, fg: g2, dx: 2.35, dy: -1.75 }).unwrap();

    let expected = graph.eval(over).unwrap();
    let fused = graph.eval_fused(over).unwrap();
    let (fw, fh, fused_u8) = graph.eval_fused_rgba8(over).unwrap();
    assert_eq!((fw, fh), (w, h));
    for (p_exp, p_fus) in expected.pixels.iter().zip(fused.pixels.iter()) {
        for c in 0..4 {
            assert_eq!(p_exp[c].to_bits(), p_fus[c].to_bits());
        }
    }
    assert_eq!(fused_u8, expected.to_rgba8());

    // Dimension mismatch and cycle detection fail cleanly
    let bad_fg = ImageRgba::filled(16, 16, cfg.max_dim, [0.5, 0.5, 0.5, 1.0]).unwrap();
    let bad_id = graph.add_node(CompOp::Source(bad_fg)).unwrap();
    let bad_over = graph.add_node(CompOp::TransformOver { bg: bg_id, fg: bad_id, dx: 0.0, dy: 0.0 }).unwrap();
    assert_eq!(graph.eval_fused(bad_over), Err(GraphError::Image(ImageError::InvalidDimensions)));

    graph.set_op(bg_id, CompOp::ColorGrade { input: over, grade: grade1 }).unwrap_err();
}
