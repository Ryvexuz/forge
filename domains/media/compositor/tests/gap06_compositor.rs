use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::ocio_lut::{LutDomain, bake_aces_srgb_lut3d, create_aces_srgb_display_processor};
use color::{ColorPipeline, ColorPipelineSpec};
use compositor::{
    CompGraph, CompOp, GraphError, Homography, ImageError, ImageRgba, Lut3DInterpolation,
    Lut3DSource, MergeMode, PlanarQuad, PlanarTrackParams, apply_gaussian_blur,
    apply_ocio_transform, apply_planar_warp, decode_exr, encode_exr, encode_exr_with_compression,
    track_planar_homography,
};
use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples,
};

fn synthetic_texture(x: f64, y: f64) -> [f32; 4] {
    // Rich multi-frequency smooth texture with distinct X/Y asymmetries and localized blobs
    // so both horizontal, vertical, rotational, and projective gradients are well-conditioned.
    let cx = x - 64.0;
    let cy = y - 64.0;
    let env = (-(cx * cx + cy * cy) / (44.0 * 44.0)).exp();
    let w1 = (0.19 * cx + 0.07 * cy).cos() * (0.17 * cy - 0.05 * cx).sin();
    let w2 = 0.5 * (0.37 * cx - 0.13 * cy).sin() * (0.29 * cy + 0.11 * cx).cos();
    let blob1 = 0.45 * (-(((x - 48.0).powi(2) + (y - 52.0).powi(2)) / 36.0)).exp();
    let blob2 = -0.35 * (-(((x - 78.0).powi(2) + (y - 74.0).powi(2)) / 42.0)).exp();
    let blob3 = 0.30 * (-(((x - 76.0).powi(2) + (y - 46.0).powi(2)) / 28.0)).exp();
    let v = (0.48 + env * (0.28 * w1 + 0.18 * w2) + blob1 + blob2 + blob3).clamp(0.02, 0.98) as f32;
    [v, (v * 0.85 + 0.05).min(1.0), (v * 0.6 + 0.1).min(1.0), 1.0]
}

fn render_synthetic_frame(w: usize, h: usize, inv_h: Option<&Homography>) -> ImageRgba {
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let p = match inv_h {
                Some(ih) => {
                    if let Some([sx, sy]) = ih.transform_point(x as f64, y as f64) {
                        synthetic_texture(sx, sy)
                    } else {
                        [0.0, 0.0, 0.0, 1.0]
                    }
                }
                None => synthetic_texture(x as f64, y as f64),
            };
            pixels.push(p);
        }
    }
    ImageRgba::from_pixels(w, h, 4096, pixels).unwrap()
}

fn max_corner_error(a: &[[f64; 2]; 4], b: &[[f64; 2]; 4]) -> f64 {
    let mut max_err = 0.0_f64;
    for i in 0..4 {
        let d = ((a[i][0] - b[i][0]).powi(2) + (a[i][1] - b[i][1]).powi(2)).sqrt();
        max_err = max_err.max(d);
    }
    max_err
}

#[test]
fn planar_homography_tracker_under_half_pixel_and_negative_checks() {
    let (w, h) = (128, 128);
    let quad = PlanarQuad {
        corners: [[36.0, 36.0], [92.0, 36.0], [92.0, 92.0], [36.0, 92.0]],
    };

    // Real perspective warp: translation + rotation + scale + projective keystone foreshortening.
    let true_dst = [
        [41.4, 33.2], // TL shifted right & up
        [98.1, 38.7], // TR rotated & tilted
        [93.3, 95.8], // BR perspective foreshortened
        [37.8, 88.6], // BL sheared & lifted
    ];
    let h_true = Homography::from_quad_correspondences(quad.corners, true_dst).unwrap();
    // Confirm this is genuinely projective (non-zero perspective terms), not merely affine.
    assert!(
        h_true.m[2][0].abs() > 1e-5 || h_true.m[2][1].abs() > 1e-5,
        "test warp must be genuinely projective, got {:?}",
        h_true.m
    );
    let h_true_inv = h_true.inverse().unwrap();

    // Render frame1 analytically via H_true^-1 (independent of compositor warp code!).
    let f0 = render_synthetic_frame(w, h, None);
    let f1 = render_synthetic_frame(w, h, Some(&h_true_inv));

    // Track WITHOUT providing initial_homography.
    let res = track_planar_homography(&f0, &f1, quad, &PlanarTrackParams::default())
        .expect("planar homography tracker must converge");

    let err_px = max_corner_error(&res.corners, &true_dst);
    assert!(
        err_px < 0.5,
        "4-point homography corner error {err_px:.4} px >= 0.5 px (corners={:?}, true={:?}, ncc={:.5}, rmse={:.5})",
        res.corners,
        true_dst,
        res.ncc_score,
        res.rmse
    );
    assert!(
        res.ncc_score > 0.99,
        "expected high NCC, got {}",
        res.ncc_score
    );
    assert!(res.rmse < 0.02, "expected low RMSE, got {}", res.rmse);

    // Perturbation negative check: perturbing one true corner by +1.5 px must exceed 0.5 px.
    let mut perturbed_dst = true_dst;
    perturbed_dst[2][0] += 1.5;
    assert!(
        max_corner_error(&res.corners, &perturbed_dst) > 0.5,
        "1.5 px corner perturbation must trigger > 0.5 px error"
    );

    // Identity frame check: zero motion should be near-exact.
    let id_res = track_planar_homography(&f0, &f0, quad, &PlanarTrackParams::default()).unwrap();
    let id_err = max_corner_error(&id_res.corners, &quad.corners);
    assert!(
        id_err < 1e-3,
        "identity tracking error {id_err:.6} px too large"
    );
    assert!(id_res.ncc_score > 0.9999);

    // Negative check: flat/textureless frame must be rejected (returns None).
    let flat = ImageRgba::filled(w, h, 4096, [0.4, 0.4, 0.4, 1.0]).unwrap();
    assert!(track_planar_homography(&f0, &flat, quad, &PlanarTrackParams::default()).is_none());
    assert!(track_planar_homography(&flat, &f1, quad, &PlanarTrackParams::default()).is_none());

    // Negative check: collinear / degenerate quad must be rejected.
    let degenerate = PlanarQuad {
        corners: [[10.0, 10.0], [20.0, 20.0], [30.0, 30.0], [10.0, 40.0]],
    };
    assert!(Homography::from_quad_correspondences(degenerate.corners, true_dst).is_none());
    assert!(track_planar_homography(&f0, &f1, degenerate, &PlanarTrackParams::default()).is_none());

    // End-to-end PlanarWarp alignment check: warping f0 by tracked H must align with f1.
    let warped = apply_planar_warp(&f0, &res.homography).unwrap();
    let mut sq = 0.0_f64;
    let mut count = 0usize;
    for y in 44..84 {
        for x in 44..84 {
            let d = warped.luma(x, y) - f1.luma(x, y);
            sq += d * d;
            count += 1;
        }
    }
    let warp_rmse = (sq / count as f64).sqrt();
    assert!(
        warp_rmse < 0.02,
        "PlanarWarp with tracked homography must align f0 to f1 (rmse={warp_rmse:.5})"
    );
}

#[test]
fn float_exr_roundtrip_preserves_hdr_and_sub_unit_precision() {
    let (w, h) = (8, 4);
    let mut pixels = Vec::with_capacity(w * h);
    let samples: [[f32; 4]; 8] = [
        [0.0, 0.0, 0.0, 0.0],
        [1e-5, 0.0001234, 0.00390625, 0.25],
        [0.18, 0.1800001, 0.5, 0.73],
        [1.0, 1.0, 1.0, 1.0],
        [2.5, 1.25, 0.75, 1.0],
        [12.75, 4.125, 0.015625, 0.5],
        [64.125, 0.0, 100.5, 0.99],
        [-0.05, 0.1234567, 8.875, 1.0],
    ];
    for y in 0..h {
        for x in 0..w {
            let mut p = samples[(x + y) % samples.len()];
            p[0] += y as f32 * 0.125;
            pixels.push(p);
        }
    }
    let img = ImageRgba::from_pixels(w, h, 4096, pixels).unwrap();

    // Default lossless ZIP16 f32 round-trip must be bit-for-bit identical.
    let bytes = encode_exr(&img).unwrap();
    let decoded = decode_exr(&bytes).unwrap();
    assert_eq!((decoded.width, decoded.height), (w, h));
    for (i, (orig, dec)) in img.pixels.iter().zip(decoded.pixels.iter()).enumerate() {
        for c in 0..4 {
            assert_eq!(
                orig[c].to_bits(),
                dec[c].to_bits(),
                "EXR f32 bit mismatch at pixel {i} channel {c}: {} vs {}",
                orig[c],
                dec[c]
            );
        }
    }

    // Explicit uncompressed & PIZ lossless round-trips also match bit-for-bit.
    for comp in [ExrCompression::None, ExrCompression::Piz] {
        let b = encode_exr_with_compression(&img, comp).unwrap();
        let d = decode_exr(&b).unwrap();
        assert_eq!(d.pixels, img.pixels, "EXR {comp:?} round-trip mismatch");
    }

    // Lossy EXR compression must be rejected explicitly.
    assert!(matches!(
        encode_exr_with_compression(&img, ExrCompression::B44),
        Err(ImageError::CorruptExr(_))
    ));

    // Corrupt EXR bytes must be rejected cleanly.
    assert!(matches!(
        decode_exr(b"not an exr"),
        Err(ImageError::CorruptExr(_))
    ));

    // Half-float (f16) RGB-only EXR decodes cleanly with alpha defaulting to 1.0 and HDR > 1.0 preserved.
    // f16 bits: 2.5 = 0x4100, 0.5 = 0x3800, 0.25 = 0x3400, 0.0 = 0x0000
    let f16_exr = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width: 2,
            height: 1,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: 2,
            height: 1,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels: vec![
                ExrChannel {
                    name: "R".to_string(),
                    samples: ExrSamples::F16Bits(vec![0x4100, 0x3800]),
                },
                ExrChannel {
                    name: "G".to_string(),
                    samples: ExrSamples::F16Bits(vec![0x3800, 0x3400]),
                },
                ExrChannel {
                    name: "B".to_string(),
                    samples: ExrSamples::F16Bits(vec![0x3400, 0x0000]),
                },
            ],
        }],
    };
    let f16_bytes = mediaio::exr::encode_exr(&f16_exr).unwrap();
    let f16_img = decode_exr(&f16_bytes).unwrap();
    assert_eq!(f16_img.get(0, 0), [2.5, 0.5, 0.25, 1.0]);
    assert_eq!(f16_img.get(1, 0), [0.5, 0.25, 0.0, 1.0]);
}

fn f16_rgb_exr(r: Vec<u16>, g: Vec<u16>, b: Vec<u16>) -> Vec<u8> {
    let width = r.len() as u32;
    let exr = ExrImage {
        display_window: ExrBounds {
            min_x: 0,
            min_y: 0,
            width,
            height: 1,
        },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width,
            height: 1,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels: vec![
                ExrChannel {
                    name: "R".to_string(),
                    samples: ExrSamples::F16Bits(r),
                },
                ExrChannel {
                    name: "G".to_string(),
                    samples: ExrSamples::F16Bits(g),
                },
                ExrChannel {
                    name: "B".to_string(),
                    samples: ExrSamples::F16Bits(b),
                },
            ],
        }],
    };
    mediaio::exr::encode_exr(&exr).unwrap()
}

#[test]
fn f16_exr_decode_edge_cases_subnormal_signed_zero_and_non_finite() {
    // Smallest f16 subnormal (2^-24), largest subnormal, smallest normal (2^-14), max finite, -0.0.
    let img = decode_exr(&f16_rgb_exr(
        vec![0x0001, 0x8000],
        vec![0x03ff, 0x7bff],
        vec![0x0400, 0x3c00],
    ))
    .unwrap();
    let p0 = img.get(0, 0);
    let p1 = img.get(1, 0);
    assert_eq!(p0[0].to_bits(), 2.0_f32.powi(-24).to_bits());
    assert_eq!(p0[1].to_bits(), (1023.0_f32 * 2.0_f32.powi(-24)).to_bits());
    assert_eq!(p0[2].to_bits(), 2.0_f32.powi(-14).to_bits());
    assert_eq!(p1[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(p1[1], 65504.0);
    assert_eq!(p1[2], 1.0);

    // Infinity, quiet NaN and signalling NaN half samples are all rejected as non-finite.
    for bad in [0x7c00_u16, 0xfc00, 0x7e00, 0x7c01, 0xfdff] {
        assert!(
            matches!(
                decode_exr(&f16_rgb_exr(vec![bad], vec![0x3c00], vec![0x3c00])),
                Err(ImageError::InvalidValue)
            ),
            "f16 bits {bad:#06x} must be rejected"
        );
    }
}

#[test]
fn comp_op_merge_modes_linear_hdr_and_mix() {
    let bg = ImageRgba::filled(4, 4, 64, [0.4, 0.6, 0.2, 1.0]).unwrap();
    let fg = ImageRgba::filled(4, 4, 64, [1.5, 0.5, 0.8, 1.0]).unwrap();

    let eval_mode = |mode: MergeMode, mix: f32| -> [f32; 4] {
        let mut g = CompGraph::new(8);
        let b = g.add_node(CompOp::Source(bg.clone())).unwrap();
        let f = g.add_node(CompOp::Source(fg.clone())).unwrap();
        let m = g
            .add_node(CompOp::Merge {
                bg: b,
                fg: f,
                mode,
                mix,
            })
            .unwrap();
        let out = g.eval(m).unwrap();
        let fused = g.eval_fused(m).unwrap();
        assert_eq!(out, fused, "eval_fused must match eval for Merge({mode:?})");
        out.get(0, 0)
    };

    // Over preserves HDR > 1.0 foreground.
    let p_over = eval_mode(MergeMode::Over, 1.0);
    assert!((p_over[0] - 1.5).abs() < 1e-6);
    assert!((p_over[1] - 0.5).abs() < 1e-6);
    assert!((p_over[3] - 1.0).abs() < 1e-6);

    // Mix == 0 leaves background untouched.
    let p_zero = eval_mode(MergeMode::Over, 0.0);
    assert_eq!(p_zero, [0.4, 0.6, 0.2, 1.0]);

    // Add sums linear HDR values without clamping at 1.0.
    let p_add = eval_mode(MergeMode::Add, 1.0);
    assert!((p_add[0] - 1.9).abs() < 1e-5);
    assert!((p_add[1] - 1.1).abs() < 1e-5);
    assert!((p_add[2] - 1.0).abs() < 1e-5);

    // Multiply scales linear channels.
    let p_mul = eval_mode(MergeMode::Multiply, 1.0);
    assert!((p_mul[0] - 0.6).abs() < 1e-5);
    assert!((p_mul[1] - 0.3).abs() < 1e-5);
    assert!((p_mul[2] - 0.16).abs() < 1e-5);

    // Screen uses b + f - b*f in [0,1] and max(b,f) for HDR > 1.0.
    let p_scr = eval_mode(MergeMode::Screen, 1.0);
    assert!((p_scr[0] - 1.5).abs() < 1e-5);
    assert!((p_scr[1] - (0.6 + 0.5 - 0.3)).abs() < 1e-5);
    assert!((p_scr[2] - (0.2 + 0.8 - 0.16)).abs() < 1e-5);

    // Subtract floors at 0.0.
    let p_sub = eval_mode(MergeMode::Subtract, 1.0);
    assert!((p_sub[0] - 0.0).abs() < 1e-5);
    assert!((p_sub[1] - 0.1).abs() < 1e-5);

    // Max / Min.
    let p_max = eval_mode(MergeMode::Max, 1.0);
    assert_eq!(p_max, [1.5, 0.6, 0.8, 1.0]);
    let p_min = eval_mode(MergeMode::Min, 1.0);
    assert_eq!(p_min, [0.4, 0.5, 0.2, 1.0]);

    // Invalid mix rejected.
    let mut g = CompGraph::new(8);
    let b = g.add_node(CompOp::Source(bg)).unwrap();
    let f = g.add_node(CompOp::Source(fg)).unwrap();
    assert!(
        g.add_node(CompOp::Merge {
            bg: b,
            fg: f,
            mode: MergeMode::Over,
            mix: 1.5
        })
        .is_err()
    );
    assert!(
        g.add_node(CompOp::Merge {
            bg: b,
            fg: f,
            mode: MergeMode::Over,
            mix: f32::NAN
        })
        .is_err()
    );
}

#[test]
fn comp_op_gaussian_blur_symmetry_energy_and_premul_alpha() {
    // 1. Uniform HDR field stays constant (zero border vignetting).
    let flat = ImageRgba::filled(15, 15, 64, [2.5, 0.5, 0.25, 1.0]).unwrap();
    let flat_blur = apply_gaussian_blur(&flat, 2.0, 2.0).unwrap();
    for p in &flat_blur.pixels {
        assert!((p[0] - 2.5).abs() < 1e-5);
        assert!((p[1] - 0.5).abs() < 1e-5);
        assert!((p[2] - 0.25).abs() < 1e-5);
        assert!((p[3] - 1.0).abs() < 1e-5);
    }

    // 2. HDR impulse spreads symmetrically and conserves total energy.
    let (w, h) = (25, 25);
    let mut px = vec![[0.0_f32, 0.0, 0.0, 1.0]; w * h];
    px[12 * w + 12] = [10.0, 4.0, 2.0, 1.0];
    let impulse = ImageRgba::from_pixels(w, h, 64, px).unwrap();

    let mut g = CompGraph::new(8);
    let src = g.add_node(CompOp::Source(impulse.clone())).unwrap();
    let blur_id = g
        .add_node(CompOp::GaussianBlur {
            input: src,
            sigma_x: 1.8,
            sigma_y: 1.8,
        })
        .unwrap();
    let out = g.eval(blur_id).unwrap();
    assert_eq!(out, g.eval_fused(blur_id).unwrap());

    let center = out.get(12, 12)[0];
    assert!(
        center > 0.1 && center < 2.0,
        "peak must spread cleanly, got {center}"
    );
    // 4-way symmetry
    for d in 1..=4 {
        let r = out.get(12 + d, 12)[0];
        let l = out.get(12 - d, 12)[0];
        let dn = out.get(12, 12 + d)[0];
        let up = out.get(12, 12 - d)[0];
        assert!((r - l).abs() < 1e-6);
        assert!((r - dn).abs() < 1e-6);
        assert!((r - up).abs() < 1e-6);
    }
    // Energy conservation across the interior
    let sum_r: f32 = out.pixels.iter().map(|p| p[0]).sum();
    assert!(
        (sum_r - 10.0).abs() < 1e-3,
        "HDR Gaussian energy drift: {sum_r}"
    );

    // 3. Premultiplied alpha correctness: transparent red neighbor must NOT bleed red into opaque blue.
    let mut alpha_px = vec![[10.0_f32, 0.0, 0.0, 0.0]; 9 * 9];
    alpha_px[4 * 9 + 4] = [0.0, 0.0, 1.0, 1.0];
    let alpha_img = ImageRgba::from_pixels(9, 9, 64, alpha_px).unwrap();
    let alpha_blur = apply_gaussian_blur(&alpha_img, 1.2, 1.2).unwrap();
    for p in &alpha_blur.pixels {
        assert!(
            p[0] < 1e-6,
            "transparent red must not bleed into blurred blue: {p:?}"
        );
        if p[3] > 1e-5 {
            assert!(
                (p[2] - 1.0).abs() < 1e-4,
                "unpremultiplied color must remain pure blue: {p:?}"
            );
        }
    }

    // 4. Zero sigma is exact identity; invalid sigma rejected.
    assert_eq!(apply_gaussian_blur(&impulse, 0.0, 0.0).unwrap(), impulse);
    assert!(
        g.add_node(CompOp::GaussianBlur {
            input: src,
            sigma_x: -1.0,
            sigma_y: 1.0
        })
        .is_err()
    );
    assert!(
        g.add_node(CompOp::GaussianBlur {
            input: src,
            sigma_x: 300.0,
            sigma_y: 1.0
        })
        .is_err()
    );
}

#[test]
fn comp_op_ocio_transform_and_lut3d_parity_with_ocio_native() {
    // Build a linear HDR test chart spanning darks, midtones, saturated colors, and HDR > 1.0.
    let (w, h) = (16, 8);
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / (w - 1) as f32;
            let fy = y as f32 / (h - 1) as f32;
            let r = (fx * fx) * 4.0;
            let g = (fy * 0.8 + 0.02) * 2.0;
            let b = ((1.0 - fx) * fy) * 1.5;
            let a = (0.2 + 0.8 * fx).clamp(0.0, 1.0);
            pixels.push([r, g, b, a]);
        }
    }
    let linear_img = ImageRgba::from_pixels(w, h, 4096, pixels).unwrap();

    // 1. Real OCIO 2.6.0 native ACES 2.0 display transform through CompOp::OcioTransform.
    let spec = ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb);
    let pipeline = spec.build().expect("staged OCIO native bridge must load");
    assert!(
        pipeline.is_ocio_native(),
        "expected real ocio_native backend"
    );

    let mut g = CompGraph::new(16);
    let src_id = g.add_node(CompOp::Source(linear_img.clone())).unwrap();
    let ocio_id = g
        .add_node(CompOp::OcioTransform {
            input: src_id,
            spec: spec.clone(),
        })
        .unwrap();

    let comp_out = g.eval(ocio_id).unwrap();
    let comp_fused = g.eval_fused(ocio_id).unwrap();
    let (fw, fh, comp_u8) = g.eval_fused_rgba8(ocio_id).unwrap();
    let (dw, dh, disp_u8) = g.eval_to_display_rgba8(src_id, &pipeline).unwrap();
    assert_eq!((fw, fh), (w, h));
    assert_eq!((dw, dh), (w, h));
    assert_eq!(comp_out, comp_fused);
    assert_eq!(comp_u8, comp_out.to_rgba8());
    assert_eq!(disp_u8, comp_u8);

    // Compare directly against raw ocio_native::create_aces_srgb_display_processor.
    let raw_proc = create_aces_srgb_display_processor(WorkingSpace::LinearSrgb).unwrap();
    let mut raw_pixels = linear_img.pixels.clone();
    raw_proc
        .apply_rgba_f32_parallel(w as u32, h as u32, &mut raw_pixels)
        .unwrap();
    for (i, (c_px, r_px)) in comp_out.pixels.iter().zip(raw_pixels.iter()).enumerate() {
        for ch in 0..3 {
            assert!(
                (c_px[ch] - r_px[ch]).abs() < 1e-6,
                "OCIO parity mismatch at px {i} ch {ch}: {} vs {}",
                c_px[ch],
                r_px[ch]
            );
        }
        assert_eq!(
            c_px[3], linear_img.pixels[i][3],
            "OCIO transform must preserve alpha"
        );
    }

    // 2. OCIO native colorspace round-trip: Linear Rec.709 (sRGB) -> ACEScg -> Linear Rec.709 (sRGB).
    let to_aces = g
        .add_node(CompOp::OcioTransform {
            input: src_id,
            spec: ColorPipelineSpec::ocio_colorspace("Linear Rec.709 (sRGB)", "ACEScg"),
        })
        .unwrap();
    let back_lin = g
        .add_node(CompOp::OcioTransform {
            input: to_aces,
            spec: ColorPipelineSpec::ocio_colorspace("ACEScg", "Linear Rec.709 (sRGB)"),
        })
        .unwrap();
    let roundtrip = g.eval(back_lin).unwrap();
    for (i, (orig, rt)) in linear_img
        .pixels
        .iter()
        .zip(roundtrip.pixels.iter())
        .enumerate()
    {
        for ch in 0..4 {
            assert!(
                (orig[ch] - rt[ch]).abs() < 1e-4,
                "ACEScg round-trip error at px {i} ch {ch}: {} vs {}",
                orig[ch],
                rt[ch]
            );
        }
    }

    // 3. Pure-Rust fallback ColorPipelineSpec::rust_view also works cleanly through CompOp::OcioTransform.
    let rust_spec = ColorPipelineSpec::rust_view(OcioViewConfig {
        config_id: "compositor-rust-test".to_string(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    });
    let rust_direct = apply_ocio_transform(&linear_img, &rust_spec).unwrap();
    let rust_node = g
        .add_node(CompOp::OcioTransform {
            input: src_id,
            spec: rust_spec,
        })
        .unwrap();
    assert_eq!(g.eval(rust_node).unwrap(), rust_direct);

    // 4. CompOp::Lut3D with OCIO-baked HDR 3D LUT matches direct OCIO native closely.
    let baked = bake_aces_srgb_lut3d(33, WorkingSpace::LinearSrgb, LutDomain::aces_hdr_default())
        .expect("bake ACES 3D LUT");
    let lut_node = g
        .add_node(CompOp::Lut3D {
            input: src_id,
            lut: Lut3DSource::Baked(baked),
            interpolation: Lut3DInterpolation::Tetrahedral,
        })
        .unwrap();
    let lut_out = g.eval(lut_node).unwrap();
    assert_eq!(lut_out, g.eval_fused(lut_node).unwrap());
    let lut_u8 = lut_out.to_rgba8();
    let mut max_code_diff = 0u8;
    for (a, b) in lut_u8.iter().zip(comp_u8.iter()) {
        for ch in 0..3 {
            max_code_diff = max_code_diff.max(a[ch].abs_diff(b[ch]));
        }
        assert_eq!(a[3], b[3], "Lut3D must preserve alpha");
    }
    assert!(
        max_code_diff <= 2,
        "33^3 tetrahedral baked LUT must track direct OCIO within 2/255, got {max_code_diff}/255"
    );

    // 5. CompOp::Lut3D with parsed `.cube` LUT (R/B swap identity cube).
    let cube_txt = "\
TITLE \"SwapRB\"
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
0.0 0.0 0.0
0.0 0.0 1.0
0.0 1.0 0.0
0.0 1.0 1.0
1.0 0.0 0.0
1.0 0.0 1.0
1.0 1.0 0.0
1.0 1.0 1.0
";
    let cube_lut = Lut3DSource::from_cube_str(cube_txt).unwrap();
    let sample_img = ImageRgba::filled(2, 2, 64, [0.2, 0.5, 0.8, 0.6]).unwrap();
    let s_id = g.add_node(CompOp::Source(sample_img)).unwrap();
    let cube_id = g
        .add_node(CompOp::Lut3D {
            input: s_id,
            lut: cube_lut,
            interpolation: Lut3DInterpolation::Trilinear,
        })
        .unwrap();
    let swapped = g.eval(cube_id).unwrap().get(0, 0);
    assert!((swapped[0] - 0.8).abs() < 1e-6);
    assert!((swapped[1] - 0.5).abs() < 1e-6);
    assert!((swapped[2] - 0.2).abs() < 1e-6);
    assert!((swapped[3] - 0.6).abs() < 1e-6);

    // 6. Cycle detection and cache invalidation across new ops.
    assert_eq!(
        g.set_op(
            src_id,
            CompOp::GaussianBlur {
                input: ocio_id,
                sigma_x: 1.0,
                sigma_y: 1.0,
            }
        ),
        Err(GraphError::CycleDetected)
    );

    // 7. eval_with_color_pipeline matches CompOp::OcioTransform bit-for-bit, and 1-channel perturbation is detected.
    let via_helper = g.eval_with_color_pipeline(src_id, &pipeline).unwrap();
    assert_eq!(via_helper, comp_out);

    let mut perturbed_img = linear_img.clone();
    perturbed_img.pixels[0][0] += 0.25;
    let pert_src = g.add_node(CompOp::Source(perturbed_img)).unwrap();
    let pert_ocio = g
        .add_node(CompOp::OcioTransform {
            input: pert_src,
            spec: spec.clone(),
        })
        .unwrap();
    let pert_u8 = g.eval(pert_ocio).unwrap().to_rgba8();
    assert!(
        pert_u8[0][0].abs_diff(comp_u8[0][0]) > 1,
        "1-channel perturbation must produce measurable display delta"
    );

    // 8. Replacing an OcioTransform op's spec invalidates both frame cache and compiled pipeline cache.
    let alt_spec = ColorPipelineSpec::rust_view(OcioViewConfig {
        config_id: "compositor-alt".to_string(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::AgxPunchy,
        exposure_stops: 0.5,
        look_lut: None,
    });
    g.set_op(
        ocio_id,
        CompOp::OcioTransform {
            input: src_id,
            spec: alt_spec.clone(),
        },
    )
    .unwrap();
    let updated = g.eval(ocio_id).unwrap();
    assert_ne!(
        updated, comp_out,
        "set_op must invalidate cached OCIO pipeline and output"
    );
    assert_eq!(
        updated,
        apply_ocio_transform(&linear_img, &alt_spec).unwrap()
    );
    let _ = ColorPipeline::from_spec(&spec).unwrap();
}

#[test]
fn comp_op_planar_warp_graph_pipeline_and_large_perspective_track() {
    let (w, h) = (128, 128);
    let quad = PlanarQuad {
        corners: [[34.0, 34.0], [86.0, 34.0], [86.0, 86.0], [34.0, 86.0]],
    };
    // Larger shift (~10 px) + stronger perspective keystone.
    let true_dst = [[44.5, 42.0], [98.2, 46.5], [91.4, 97.3], [40.1, 91.8]];
    let h_true = Homography::from_quad_correspondences(quad.corners, true_dst).unwrap();
    let h_inv = h_true.inverse().unwrap();
    let f0 = render_synthetic_frame(w, h, None);
    let f1 = render_synthetic_frame(w, h, Some(&h_inv));

    let res = track_planar_homography(&f0, &f1, quad, &PlanarTrackParams::default())
        .expect("large-shift perspective track must converge");
    let err_px = max_corner_error(&res.corners, &true_dst);
    assert!(
        err_px < 0.5,
        "large perspective warp corner error {err_px:.4} px >= 0.5 px"
    );

    // Full graph: Source -> PlanarWarp -> GaussianBlur -> Merge(Over) -> OcioTransform
    let mut g = CompGraph::new(16);
    let bg_id = g.add_node(CompOp::Source(f1.clone())).unwrap();
    let fg_id = g.add_node(CompOp::Source(f0)).unwrap();
    let warp_id = g
        .add_node(CompOp::PlanarWarp {
            input: fg_id,
            homography: res.homography,
        })
        .unwrap();
    let blur_id = g
        .add_node(CompOp::GaussianBlur {
            input: warp_id,
            sigma_x: 0.8,
            sigma_y: 0.8,
        })
        .unwrap();
    let merge_id = g
        .add_node(CompOp::Merge {
            bg: bg_id,
            fg: blur_id,
            mode: MergeMode::Over,
            mix: 0.5,
        })
        .unwrap();
    let ocio_id = g
        .add_node(CompOp::OcioTransform {
            input: merge_id,
            spec: ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb),
        })
        .unwrap();

    let out = g.eval(ocio_id).unwrap();
    let fused = g.eval_fused(ocio_id).unwrap();
    let (_, _, fused_u8) = g.eval_fused_rgba8(ocio_id).unwrap();
    assert_eq!(out, fused);
    assert_eq!(fused_u8, out.to_rgba8());

    // Singular homography is rejected at node validation time.
    let singular = Homography {
        m: [[1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
    };
    assert!(
        g.add_node(CompOp::PlanarWarp {
            input: fg_id,
            homography: singular,
        })
        .is_err()
    );
}
