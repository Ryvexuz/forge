use std::sync::Arc;

use color::boundary::BoundaryError;
use color::icc::{builtin_srgb_icc, encode_icc_profile};
use color::linear::srgb_to_linear_f64;
use color::ocio::{Lut3D, OcioViewConfig, ViewTransform, WorkingSpace};
use color::ocio_lut::{LutDomain, bake_aces_srgb_lut3d, create_aces_srgb_display_processor};
use color::ocio_native::{BUILTIN_STUDIO_CONFIG_V5, OcioNativeError, TransformDirection};
use color::reference::{NATIVE_TOLERANCE, PATCHES};
use color::service::{
    ColorPipeline, ColorPipelineBackend, ColorPipelineSpec, ServiceError, decode_response_v1,
    encode_response_v1, process_color_request, process_color_request_with_pipeline,
};

#[test]
fn color_pipeline_ocio_native_matches_reference_patches_and_preserves_alpha() {
    let spec = ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb);
    let pipeline = ColorPipeline::from_spec(&spec).expect("build native OCIO ACES 2.0 pipeline");
    assert_eq!(pipeline.backend(), ColorPipelineBackend::OcioNative);
    assert!(pipeline.is_ocio_native());
    assert_eq!(pipeline.spec(), Some(&spec));
    assert_eq!(pipeline.config_hash(), spec.config_hash());

    let inputs: Vec<[f32; 4]> = PATCHES.iter().map(|p| p.input()).collect();
    let transformed = pipeline
        .transform_rgba_f32(PATCHES.len() as u32, 1, &inputs)
        .expect("transform reference patches");

    for (i, (patch, &got)) in PATCHES.iter().zip(transformed.iter()).enumerate() {
        assert!(
            patch.matches_display(got),
            "patch {i} mismatch: got={got:?} expected_rgb={:?} alpha={}",
            patch.display_rgb,
            patch.alpha
        );
    }

    // 1D slice path must match 2D transform bit-for-bit.
    let mut slice_out = inputs.clone();
    pipeline
        .apply_rgba_f32_slice(&mut slice_out)
        .expect("apply_rgba_f32_slice");
    assert_eq!(slice_out, transformed);

    // Quantized RGBA8 & ServiceResponse match display_codes within 0..=1/255.
    let rgba8 = pipeline
        .transform_to_rgba8(PATCHES.len() as u32, 1, &inputs)
        .expect("transform_to_rgba8");
    let resp = pipeline
        .process_linear_rgba(PATCHES.len() as u32, 1, &inputs)
        .expect("process_linear_rgba");
    for (i, patch) in PATCHES.iter().enumerate() {
        let exp = patch.display_codes();
        for ch in 0..3 {
            assert!(
                rgba8[i][ch].abs_diff(exp[ch]) <= 1,
                "rgba8 patch {i} ch {ch}: got={} exp={}",
                rgba8[i][ch],
                exp[ch]
            );
            assert!(
                resp.code_rgb[i][ch].abs_diff(exp[ch]) <= 1,
                "resp code patch {i} ch {ch}: got={} exp={}",
                resp.code_rgb[i][ch],
                exp[ch]
            );
        }
        let exp_a = (patch.alpha * 255.0).round() as u8;
        assert_eq!(rgba8[i][3], exp_a);
    }

    // BWCOL_v1 round-trip on native OCIO response.
    let wire = encode_response_v1(&resp);
    let back = decode_response_v1(&wire).expect("decode BWCOL_v1");
    assert_eq!(back, resp);
}

#[test]
fn color_pipeline_ocio_native_colorspace_roundtrip_and_thread_safety() {
    let to_aces = ColorPipeline::ocio_colorspace("Linear Rec.709 (sRGB)", "ACEScg")
        .expect("Linear Rec.709 -> ACEScg");
    let to_rec709 = ColorPipeline::ocio_colorspace("ACEScg", "Linear Rec.709 (sRGB)")
        .expect("ACEScg -> Linear Rec.709");

    let src = vec![
        [0.18_f32, 0.18, 0.18, 1.0],
        [0.85, 0.25, 0.10, 0.5],
        [2.5, 0.4, 1.2, 0.0],
        [0.05, 0.6, 0.9, 0.75],
    ];
    let in_aces = to_aces.transform_rgba_f32(2, 2, &src).unwrap();
    // Saturated red changes under Rec.709 -> AP1 primaries.
    assert!((in_aces[1][0] - src[1][0]).abs() > 0.05);
    let back = to_rec709.transform_rgba_f32(2, 2, &in_aces).unwrap();
    for (a, b) in src.iter().zip(back.iter()) {
        for ch in 0..4 {
            assert!(
                (a[ch] - b[ch]).abs() < 1e-4,
                "roundtrip mismatch ch={ch}: got={} exp={}",
                b[ch],
                a[ch]
            );
        }
    }

    // Verify Send + Sync concurrent evaluation across threads.
    let shared = Arc::new(
        ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb).expect("cached build"),
    );
    let expected = shared
        .transform_rgba_f32(2, 2, &src)
        .expect("single-thread ref");
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = Arc::clone(&shared);
            let s = src.clone();
            handles.push(scope.spawn(move || p.transform_rgba_f32(2, 2, &s).unwrap()));
        }
        for h in handles {
            assert_eq!(h.join().unwrap(), expected);
        }
    });
}

#[test]
fn color_pipeline_service_request_supports_rust_and_ocio_native() {
    let srgb_icc = encode_icc_profile(&builtin_srgb_icc());
    let pixels = vec![
        [0.0_f32, 0.0, 0.0, 1.0],
        [0.25, 0.50, 0.75, 0.5],
        [0.90, 0.35, 0.15, 1.0],
        [1.0, 1.0, 1.0, 0.25],
    ];

    // 1. RustView through process_color_request_with_pipeline matches legacy process_color_request.
    let view_cfg = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    };
    let legacy = process_color_request(
        4,
        1,
        &pixels,
        &srgb_icc,
        &srgb_icc,
        "relative_colorimetric",
        view_cfg.clone(),
    )
    .unwrap();
    let rust_pipe = ColorPipeline::rust_view(view_cfg).unwrap();
    assert_eq!(rust_pipe.backend(), ColorPipelineBackend::RustView);
    let via_pipe = process_color_request_with_pipeline(
        4,
        1,
        &pixels,
        &srgb_icc,
        &srgb_icc,
        "relative_colorimetric",
        &rust_pipe,
    )
    .unwrap();
    for (a, b) in legacy.float_rgb.iter().zip(via_pipe.float_rgb.iter()) {
        for ch in 0..3 {
            assert!((a[ch] - b[ch]).abs() <= 1e-5);
        }
    }

    // 2. Native OCIO ACES 2.0 through process_color_request_with_pipeline matches direct OCIO CPU processor.
    let native_pipe = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb).unwrap();
    let native_resp = process_color_request_with_pipeline(
        4,
        1,
        &pixels,
        &srgb_icc,
        &srgb_icc,
        "relative_colorimetric",
        &native_pipe,
    )
    .unwrap();

    let direct_proc = create_aces_srgb_display_processor(WorkingSpace::LinearSrgb).unwrap();
    let mut direct_in: Vec<[f32; 4]> = pixels
        .iter()
        .map(|p| {
            [
                srgb_to_linear_f64(f64::from(p[0])) as f32,
                srgb_to_linear_f64(f64::from(p[1])) as f32,
                srgb_to_linear_f64(f64::from(p[2])) as f32,
                p[3],
            ]
        })
        .collect();
    direct_proc.apply_rgba_f32(4, 1, &mut direct_in).unwrap();

    for (got, exp) in native_resp.float_rgb.iter().zip(direct_in.iter()) {
        for ch in 0..3 {
            assert!(
                (got[ch] - exp[ch]).abs() <= 1e-4,
                "service ocio_native mismatch ch={ch}: got={} exp={}",
                got[ch],
                exp[ch]
            );
        }
    }
    // White [1,1,1] under ACES 2.0 SDR Rec.709 compresses to ~0.7067, proving OCIO ran (not identity).
    assert!(
        (native_resp.float_rgb[3][0] - 0.7067).abs() < 0.01,
        "expected ACES 2.0 SDR white compression (~0.7067), got {}",
        native_resp.float_rgb[3][0]
    );
}

#[test]
fn color_pipeline_lut3d_and_custom_processor_paths() {
    let baked = bake_aces_srgb_lut3d(65, WorkingSpace::LinearSrgb, LutDomain::aces_hdr_default())
        .expect("bake 65^3 ACES LUT");
    let lut_pipe = ColorPipeline::from_baked_lut(baked.clone(), true).expect("baked LUT pipeline");
    assert_eq!(lut_pipe.backend(), ColorPipelineBackend::BakedLut3D);

    let inputs: Vec<[f32; 4]> = PATCHES.iter().map(|p| p.input()).collect();
    let lut_codes = lut_pipe
        .transform_to_rgba8(PATCHES.len() as u32, 1, &inputs)
        .unwrap();
    for (i, patch) in PATCHES.iter().enumerate() {
        let exp = patch.display_codes();
        for ch in 0..3 {
            assert!(
                lut_codes[i][ch].abs_diff(exp[ch]) <= 2,
                "baked LUT patch {i} ch {ch}: got={} exp={}",
                lut_codes[i][ch],
                exp[ch]
            );
        }
        assert_eq!(lut_codes[i][3], (patch.alpha * 255.0).round() as u8);
    }

    // Cube LUT pipeline (inverted RGB ramp).
    let cube_txt = "\
LUT_3D_SIZE 2
0.0 0.0 0.0
0.8 0.0 0.0
0.0 0.7 0.0
0.8 0.7 0.0
0.0 0.0 0.6
0.8 0.0 0.6
0.0 0.7 0.6
0.8 0.7 0.6
";
    let cube = Lut3D::parse_cube(cube_txt).unwrap();
    let cube_pipe = ColorPipeline::from_cube_lut(cube).unwrap();
    assert_eq!(cube_pipe.backend(), ColorPipelineBackend::CubeLut3D);
    let out = cube_pipe
        .transform_rgba_f32(1, 1, &[[0.5, 0.5, 0.5, 0.42]])
        .unwrap();
    assert!((out[0][0] - 0.4).abs() < 1e-5);
    assert!((out[0][1] - 0.35).abs() < 1e-5);
    assert!((out[0][2] - 0.3).abs() < 1e-5);
    assert_eq!(out[0][3], 0.42);

    // Wrapping an existing Arc<OcioStaticCpuProcessor>.
    let raw_proc = Arc::new(create_aces_srgb_display_processor(WorkingSpace::LinearSrgb).unwrap());
    let custom_pipe = ColorPipeline::from_ocio_processor(raw_proc, "custom-aces2").unwrap();
    assert!(custom_pipe.is_ocio_native());
    assert!(custom_pipe.spec().is_none());
    let custom_out = custom_pipe
        .transform_rgba_f32(PATCHES.len() as u32, 1, &inputs)
        .unwrap();
    for (patch, &got) in PATCHES.iter().zip(custom_out.iter()) {
        assert!((got[0] - patch.display_rgb[0]).abs() <= NATIVE_TOLERANCE);
    }
}

#[test]
fn color_pipeline_rejects_invalid_inputs_and_configs() {
    let pipe = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb).unwrap();

    // Non-finite pixel rejected before FFI.
    assert!(matches!(
        pipe.transform_rgba_f32(1, 1, &[[f32::NAN, 0.0, 0.0, 1.0]]),
        Err(ServiceError::Boundary(BoundaryError::NonFiniteSample {
            pixel: 0,
            channel: 0
        }))
    ));
    assert!(matches!(
        pipe.apply_rgba_f32_slice(&mut [[0.0, f32::INFINITY, 0.0, 1.0]]),
        Err(ServiceError::Boundary(BoundaryError::NonFiniteSample {
            pixel: 0,
            channel: 1
        }))
    ));

    // Zero / mismatched dimensions rejected.
    assert!(matches!(
        pipe.transform_rgba_f32(0, 1, &[]),
        Err(ServiceError::Boundary(BoundaryError::InvalidDimensions(_)))
    ));
    assert!(matches!(
        pipe.transform_rgba_f32(2, 2, &[[0.0; 4]; 3]),
        Err(ServiceError::Boundary(BoundaryError::InvalidDimensions(_)))
    ));

    // Control characters in spec identifiers rejected.
    let bad_spec = ColorPipelineSpec::ocio_display_view(
        BUILTIN_STUDIO_CONFIG_V5,
        "Linear Rec.709 (sRGB)\n",
        "sRGB - Display",
        "ACES 2.0 - SDR 100 nits (Rec.709)",
        TransformDirection::Forward,
    );
    assert!(matches!(
        ColorPipeline::from_spec(&bad_spec),
        Err(ServiceError::Boundary(BoundaryError::InvalidIdentifier(_)))
    ));

    // Unknown OCIO color space fails closed with OcioNative error.
    let missing_cs = ColorPipelineSpec::ocio_colorspace("NoSuchSpace", "ACEScg");
    assert!(matches!(
        ColorPipeline::from_spec(&missing_cs),
        Err(ServiceError::OcioNative(OcioNativeError::Ocio(_)))
    ));
}
