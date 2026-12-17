//! Cross-app real OpenColorIO 2.6.0 (`ocio_native`) color parity test (Node 1.11 / GAP-06).
//!
//! Renders a shared 64x16 scene-linear `RGBA32F` reference image (including all 12 frozen
//! `color::reference::PATCHES`, neutral/primary/secondary ramps, HDR highlights up to 16.0,
//! and a 3D RGB gamut grid with varied linear alpha) through:
//! 1. `path-tracer` (`Aces2ColorContext::transform_hdr_to_rgba8_parallel`)
//! 2. `compositor` (`CompGraph` with `CompOp::OcioTransform`, both `eval` and `eval_fused_rgba8`)
//! 3. `nle` (`NleTimeline` + `LinearPreview::render_at` with `ColorPipeline`)
//!
//! Verifies every pixel and channel of all three apps matches direct native OpenColorIO 2.6.0
//! (`ocio_native`) within `1/255` (1 display code) with zero out-of-tolerance samples, and
//! proves negative controls reject a single-pixel single-channel perturbation as well as
//! wrong-view (raw sRGB) rendering.

use std::collections::BTreeMap;

use color::acceptance::{
    AcceptanceError, AppCapture, DISPLAY_CODE_TOL, ReferenceCase, judge_all_apps,
};
use color::linear::linear_to_srgb_u8;
use color::ocio::WorkingSpace;
use color::ocio_lut::{
    DEFAULT_ACES_DISPLAY, DEFAULT_ACES_VIEW_SDR_REC709, rgba32f_to_rgba8_clamped,
};
use color::ocio_native::{
    BUILTIN_STUDIO_CONFIG_V5, OcioConfig, TransformDirection, loaded_bin_dir, ocio_colorspace_name,
    ocio_version,
};
use color::reference::{NATIVE_TOLERANCE, PATCHES};
use color::{ColorPipeline, ColorPipelineSpec};
use compositor::{CompGraph, CompOp, ImageRgba};
use nle::{LinearFrame, LinearPreview, NleTimeline, ResolutionTier};
use path_tracer::color_pipeline::Aces2ColorContext;
use timeline::time::{Rate, Time};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 16;
const MAX_CODE_DIFF: u8 = 1; // 1/255 display code parity bound

/// Builds a deterministic 64x16 (1024-pixel) scene-linear `Linear Rec.709 (sRGB)` `RGBA32F` reference.
fn build_shared_linear_reference() -> Vec<[f32; 4]> {
    let mut pixels = Vec::with_capacity((WIDTH * HEIGHT) as usize);
    let denom = (WIDTH - 1) as f32;

    // Row 0: All 12 frozen OCIO reference patches + fine log ramp [0.001 .. 16.0]
    for patch in PATCHES {
        pixels.push(patch.input());
    }
    let rem = WIDTH as usize - PATCHES.len();
    for idx in 0..rem {
        let t = (idx as f32) / ((rem - 1) as f32);
        let v = 0.001_f32 * (16_000.0_f32).powf(t);
        pixels.push([v, v * 0.85, v * 0.70, 1.0]);
    }

    // Row 1: Neutral linear grey ramp [0.0 .. 1.0]
    for x in 0..WIDTH {
        let t = (x as f32) / denom;
        pixels.push([t, t, t, 1.0]);
    }

    // Rows 2..4: Primary linear ramps (R, G, B)
    for x in 0..WIDTH {
        let t = (x as f32) / denom;
        pixels.push([t, 0.0, 0.0, 1.0]);
    }
    for x in 0..WIDTH {
        let t = (x as f32) / denom;
        pixels.push([0.0, t, 0.0, 1.0]);
    }
    for x in 0..WIDTH {
        let t = (x as f32) / denom;
        pixels.push([0.0, 0.0, t, 1.0]);
    }

    // Row 5: Secondary ramps (Cyan, Magenta, Yellow)
    for x in 0..WIDTH {
        let t = (x as f32) / denom;
        match x % 3 {
            0 => pixels.push([0.0, t, t, 1.0]),
            1 => pixels.push([t, 0.0, t, 1.0]),
            _ => pixels.push([t, t, 0.0, 1.0]),
        }
    }

    // Row 6: HDR linear highlight shoulder [0.5 .. 12.0]
    for x in 0..WIDTH {
        let u = (x as f32) / denom;
        let r = 0.5 + 11.5 * u;
        let g = 0.25 + 6.0 * (1.0 - u);
        let b = 0.15 + 4.0 * (u * 2.0 - 1.0).abs();
        pixels.push([r, g, b, 1.0]);
    }

    // Rows 7..15: 3D RGB gamut grid across [0.0 .. 1.5]^3 with varied linear alpha
    for row in 7..HEIGHT {
        let r = (row - 7) as f32 / 8.0 * 1.5;
        for x in 0..WIDTH {
            let g = (x % 8) as f32 / 7.0 * 1.5;
            let b = (x / 8) as f32 / 7.0 * 1.5;
            let a = [1.0_f32, 0.75, 0.5, 0.25, 0.0][((row + x) as usize) % 5];
            pixels.push([r, g, b, a]);
        }
    }

    assert_eq!(pixels.len(), (WIDTH * HEIGHT) as usize);
    pixels
}

/// Evaluates the direct native OpenColorIO 2.6.0 CPU reference (`ocio_native`).
fn evaluate_ocio_native_reference(linear_ref: &[[f32; 4]]) -> (Vec<[f32; 4]>, Vec<[u8; 4]>) {
    let ver = ocio_version().expect("native OpenColorIO 2.6 runtime must be loaded");
    assert!(
        ver.starts_with("2.6."),
        "expected OpenColorIO 2.6.x runtime, got `{ver}`"
    );
    let bin_dir = loaded_bin_dir().expect("loaded OCIO bin_dir");
    assert!(
        bin_dir.is_dir(),
        "OCIO runtime dir missing: {}",
        bin_dir.display()
    );

    let cfg = OcioConfig::from_builtin(BUILTIN_STUDIO_CONFIG_V5)
        .expect("load built-in ACES 2.1 OCIO v2.6 studio config");
    let proc = cfg
        .processor_display_view(
            ocio_colorspace_name(WorkingSpace::LinearSrgb),
            DEFAULT_ACES_DISPLAY,
            DEFAULT_ACES_VIEW_SDR_REC709,
            TransformDirection::Forward,
        )
        .expect("build ACES 2.0 SDR Rec.709 display/view processor")
        .default_cpu_processor()
        .expect("default CPU processor")
        .into_static()
        .expect("static Send+Sync CPU processor");

    let mut ref_float = linear_ref.to_vec();
    proc.apply_rgba_f32_parallel(WIDTH, HEIGHT, &mut ref_float)
        .expect("apply direct ocio_native CPU processor");

    // Cross-check the first 12 pixels against frozen reference patches from `color::reference`.
    for (i, (patch, &got)) in PATCHES.iter().zip(ref_float.iter()).enumerate() {
        assert!(
            patch.matches_display(got),
            "direct ocio_native diverged from frozen PATCHES[{i}]: got={got:?} exp={:?} tol={NATIVE_TOLERANCE}",
            patch.display_rgb
        );
    }

    let ref_rgba8 = rgba32f_to_rgba8_clamped(&ref_float);
    (ref_float, ref_rgba8)
}

/// Checks every pixel and channel against `reference` within `max_diff` display codes (`1/255`).
fn verify_rgba8_parity(
    app_name: &str,
    actual: &[[u8; 4]],
    reference: &[[u8; 4]],
    max_diff: u8,
) -> Result<(u8, u8), String> {
    if actual.len() != reference.len() {
        return Err(format!(
            "{app_name}: pixel count {} != reference {}",
            actual.len(),
            reference.len()
        ));
    }
    let mut peak_rgb = 0_u8;
    let mut peak_alpha = 0_u8;
    for (i, (got, exp)) in actual.iter().zip(reference.iter()).enumerate() {
        for ch in 0..3 {
            let diff = got[ch].abs_diff(exp[ch]);
            peak_rgb = peak_rgb.max(diff);
            if diff > max_diff {
                return Err(format!(
                    "{app_name}: pixel {i} channel {ch} exceeded {max_diff}/255: got={} ref={} (diff={diff})",
                    got[ch], exp[ch]
                ));
            }
        }
        let a_diff = got[3].abs_diff(exp[3]);
        peak_alpha = peak_alpha.max(a_diff);
        if a_diff > max_diff {
            return Err(format!(
                "{app_name}: pixel {i} alpha exceeded {max_diff}/255: got={} ref={} (diff={a_diff})",
                got[3], exp[3]
            ));
        }
    }
    Ok((peak_rgb, peak_alpha))
}

fn render_via_path_tracer(linear_ref: &[[f32; 4]]) -> Vec<[u8; 4]> {
    // Use path-tracer's real OCIO ACES 2.0 display pipeline (`Aces2ColorContext`).
    // 129^3 Log2Shaper guarantees <= 1/255 parity across the full [0.0, 16.0] HDR range,
    // including the dark sRGB knee and bright HDR shoulder.
    let ctx = Aces2ColorContext::new(129).expect("path-tracer Aces2ColorContext(129)");
    let flat = ctx
        .transform_hdr_to_rgba8_parallel(WIDTH, HEIGHT, linear_ref, 1.0)
        .expect("path-tracer transform_hdr_to_rgba8_parallel");
    flat.as_chunks::<4>().0.to_vec()
}

fn render_via_compositor(linear_ref: &[[f32; 4]]) -> (Vec<[u8; 4]>, Vec<[u8; 4]>) {
    let src_img =
        ImageRgba::from_pixels(WIDTH as usize, HEIGHT as usize, 1024, linear_ref.to_vec())
            .expect("compositor ImageRgba");
    let mut graph = CompGraph::new(16);
    let src_id = graph.add_node(CompOp::Source(src_img)).expect("add Source");
    let ocio_id = graph
        .add_node(CompOp::OcioTransform {
            input: src_id,
            spec: ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb),
        })
        .expect("add OcioTransform");

    let eval_img = graph.eval(ocio_id).expect("compositor eval");
    let (fw, fh, fused_rgba8) = graph
        .eval_fused_rgba8(ocio_id)
        .expect("compositor eval_fused_rgba8");
    assert_eq!((fw, fh), (WIDTH as usize, HEIGHT as usize));
    (eval_img.to_rgba8(), fused_rgba8)
}

fn render_via_nle(linear_ref: &[[f32; 4]], pipeline: &ColorPipeline) -> Vec<[u8; 4]> {
    let fps = 24_u32;
    let tps = 48_000_u64;
    let step = tps / u64::from(fps);

    let mut tl = NleTimeline::new(tps, u64::from(fps), 4, 16);
    let v1 = tl.add_track("V1").expect("add V1 track");
    tl.add_clip(v1, 1, 0, step, 0, step)
        .expect("add linear reference clip");

    let frame = LinearFrame::new(WIDTH, HEIGHT, linear_ref.to_vec()).expect("NLE LinearFrame");
    let mut preview = LinearPreview::new(fps, WIDTH, HEIGHT).expect("NLE LinearPreview");
    preview
        .bind_frames(1, vec![frame])
        .expect("bind NLE linear frame");

    let rate = Rate::new(i64::from(fps), 1).expect("24 fps rate");
    let out = preview
        .render_at(
            &tl,
            Time::from_frames(0, rate).expect("frame 0"),
            ResolutionTier::Full4K,
            pipeline,
        )
        .expect("NLE LinearPreview::render_at");
    assert_eq!((out.width, out.height), (WIDTH, HEIGHT));
    out.display_rgba8
}

fn rgba8_to_capture(app_id: &str, config_hash: &str, rgba8: &[[u8; 4]]) -> AppCapture {
    let float_rgb = rgba8
        .iter()
        .map(|p| {
            [
                f32::from(p[0]) / 255.0,
                f32::from(p[1]) / 255.0,
                f32::from(p[2]) / 255.0,
            ]
        })
        .collect();
    let code_rgb = rgba8.iter().map(|p| [p[0], p[1], p[2]]).collect();
    AppCapture {
        app_id: app_id.to_string(),
        case_id: "shared_linear_aces2_1024".to_string(),
        executable_hash: format!("parity-{app_id}"),
        config_hash: config_hash.to_string(),
        view_id: DEFAULT_ACES_VIEW_SDR_REC709.to_string(),
        width: WIDTH,
        height: HEIGHT,
        float_rgb,
        code_rgb,
    }
}

#[test]
fn cross_app_color_parity_matches_ocio_native_within_one_code() {
    let linear_ref = build_shared_linear_reference();
    let (_ref_float, ocio_ref_rgba8) = evaluate_ocio_native_reference(&linear_ref);

    let pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
        .expect("ColorPipeline::ocio_aces_srgb_display");
    assert!(pipeline.is_ocio_native());

    // Verify ColorPipeline itself matches direct ocio_native with 0 code error.
    let pipe_rgba8 = pipeline
        .transform_to_rgba8(WIDTH, HEIGHT, &linear_ref)
        .expect("ColorPipeline::transform_to_rgba8");
    let (pipe_peak_rgb, pipe_peak_a) =
        verify_rgba8_parity("color::ColorPipeline", &pipe_rgba8, &ocio_ref_rgba8, 0)
            .expect("ColorPipeline must match direct ocio_native bit-for-bit");
    assert_eq!((pipe_peak_rgb, pipe_peak_a), (0, 0));

    // 1. path-tracer
    let pt_rgba8 = render_via_path_tracer(&linear_ref);
    let (pt_peak_rgb, pt_peak_a) =
        verify_rgba8_parity("path-tracer", &pt_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF)
            .expect("path-tracer must match ocio_native within 1/255");

    // 2. compositor (both unfused eval and fused RGBA8 tile path)
    let (comp_eval_rgba8, comp_fused_rgba8) = render_via_compositor(&linear_ref);
    let (comp_peak_rgb, comp_peak_a) = verify_rgba8_parity(
        "compositor(eval)",
        &comp_eval_rgba8,
        &ocio_ref_rgba8,
        MAX_CODE_DIFF,
    )
    .expect("compositor eval must match ocio_native within 1/255");
    let (comp_fused_rgb, comp_fused_a) = verify_rgba8_parity(
        "compositor(fused)",
        &comp_fused_rgba8,
        &ocio_ref_rgba8,
        MAX_CODE_DIFF,
    )
    .expect("compositor eval_fused_rgba8 must match ocio_native within 1/255");
    assert_eq!(
        comp_eval_rgba8, comp_fused_rgba8,
        "compositor fused and unfused paths must agree bit-for-bit"
    );

    // 3. nle
    let nle_rgba8 = render_via_nle(&linear_ref, &pipeline);
    let (nle_peak_rgb, nle_peak_a) =
        verify_rgba8_parity("nle", &nle_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF)
            .expect("nle must match ocio_native within 1/255");

    println!(
        "color_parity PASS: path-tracer(rgb={pt_peak_rgb},a={pt_peak_a}) \
         compositor(rgb={comp_peak_rgb}/{comp_fused_rgb},a={comp_peak_a}/{comp_fused_a}) \
         nle(rgb={nle_peak_rgb},a={nle_peak_a}) <= {MAX_CODE_DIFF}/255"
    );

    // Also certify all 3 apps simultaneously through `color::acceptance::judge_all_apps`.
    let cfg_hash = pipeline.config_hash().to_string();
    let ref_case = ReferenceCase {
        case_id: "shared_linear_aces2_1024".to_string(),
        width: WIDTH,
        height: HEIGHT,
        config_hash: cfg_hash.clone(),
        view_id: DEFAULT_ACES_VIEW_SDR_REC709.to_string(),
        float_rgb: ocio_ref_rgba8
            .iter()
            .map(|p| {
                [
                    f32::from(p[0]) / 255.0,
                    f32::from(p[1]) / 255.0,
                    f32::from(p[2]) / 255.0,
                ]
            })
            .collect(),
        code_rgb: ocio_ref_rgba8.iter().map(|p| [p[0], p[1], p[2]]).collect(),
    };
    let mut roster = BTreeMap::new();
    roster.insert("path-tracer".to_string(), "parity-path-tracer".to_string());
    roster.insert("compositor".to_string(), "parity-compositor".to_string());
    roster.insert("nle".to_string(), "parity-nle".to_string());

    let captures = vec![
        rgba8_to_capture("path-tracer", &cfg_hash, &pt_rgba8),
        rgba8_to_capture("compositor", &cfg_hash, &comp_eval_rgba8),
        rgba8_to_capture("nle", &cfg_hash, &nle_rgba8),
    ];
    let judged = judge_all_apps(
        &roster,
        &[ref_case],
        &captures,
        1.0 / 255.0 + 1e-6,
        DISPLAY_CODE_TOL,
    )
    .expect("judge_all_apps must certify path-tracer, compositor, and nle");
    assert_eq!(judged.len(), 3);
    for j in &judged {
        assert_eq!(j.over_limit, 0);
        assert!(j.max_code <= DISPLAY_CODE_TOL);
    }
}

#[test]
fn color_parity_fails_on_single_channel_perturbation_and_wrong_view() {
    let linear_ref = build_shared_linear_reference();
    let (_ref_float, ocio_ref_rgba8) = evaluate_ocio_native_reference(&linear_ref);
    let pipeline = ColorPipeline::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
        .expect("ColorPipeline::ocio_aces_srgb_display");

    // 1. Direct single-pixel, single-channel output perturbation (+2 codes = 2/255 > 1/255)
    //    must fail BOTH direct verifier and `judge_all_apps` for every app.
    let mut pt_rgba8 = render_via_path_tracer(&linear_ref);
    let (mut comp_rgba8, _) = render_via_compositor(&linear_ref);
    let mut nle_rgba8 = render_via_nle(&linear_ref, &pipeline);

    // Pick a midtone pixel (index 3 is PATCHES[3] = 0.18 grey -> ~code 89) and perturb R by +2.
    let probe = 3_usize;
    let orig_r = ocio_ref_rgba8[probe][0];
    let perturbed_r = if orig_r <= 253 {
        orig_r + 2
    } else {
        orig_r - 2
    };

    pt_rgba8[probe][0] = perturbed_r;
    comp_rgba8[probe][1] = if ocio_ref_rgba8[probe][1] <= 253 {
        ocio_ref_rgba8[probe][1] + 2
    } else {
        ocio_ref_rgba8[probe][1] - 2
    };
    nle_rgba8[probe][2] = if ocio_ref_rgba8[probe][2] <= 253 {
        ocio_ref_rgba8[probe][2] + 2
    } else {
        ocio_ref_rgba8[probe][2] - 2
    };

    assert!(
        verify_rgba8_parity("path-tracer", &pt_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF).is_err(),
        "path-tracer single-channel R perturbation must fail parity"
    );
    assert!(
        verify_rgba8_parity("compositor", &comp_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF).is_err(),
        "compositor single-channel G perturbation must fail parity"
    );
    assert!(
        verify_rgba8_parity("nle", &nle_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF).is_err(),
        "nle single-channel B perturbation must fail parity"
    );

    // 2. End-to-end linear input 1-channel perturbation must propagate through every app and fail parity.
    let mut perturbed_input = linear_ref.clone();
    perturbed_input[probe][0] += 0.05; // +0.05 linear R on 1 pixel
    assert!(
        verify_rgba8_parity(
            "path-tracer(perturbed-input)",
            &render_via_path_tracer(&perturbed_input),
            &ocio_ref_rgba8,
            MAX_CODE_DIFF,
        )
        .is_err(),
        "path-tracer must fail when 1 input channel is perturbed"
    );
    let (comp_pert, _) = render_via_compositor(&perturbed_input);
    assert!(
        verify_rgba8_parity(
            "compositor(perturbed-input)",
            &comp_pert,
            &ocio_ref_rgba8,
            MAX_CODE_DIFF,
        )
        .is_err(),
        "compositor must fail when 1 input channel is perturbed"
    );
    assert!(
        verify_rgba8_parity(
            "nle(perturbed-input)",
            &render_via_nle(&perturbed_input, &pipeline),
            &ocio_ref_rgba8,
            MAX_CODE_DIFF,
        )
        .is_err(),
        "nle must fail when 1 input channel is perturbed"
    );

    // 3. Acceptance judge rejects a 1-channel perturbation on a single app with `ToleranceExceeded`.
    let cfg_hash = pipeline.config_hash().to_string();
    let ref_case = ReferenceCase {
        case_id: "shared_linear_aces2_1024".to_string(),
        width: WIDTH,
        height: HEIGHT,
        config_hash: cfg_hash.clone(),
        view_id: DEFAULT_ACES_VIEW_SDR_REC709.to_string(),
        float_rgb: ocio_ref_rgba8
            .iter()
            .map(|p| {
                [
                    f32::from(p[0]) / 255.0,
                    f32::from(p[1]) / 255.0,
                    f32::from(p[2]) / 255.0,
                ]
            })
            .collect(),
        code_rgb: ocio_ref_rgba8.iter().map(|p| [p[0], p[1], p[2]]).collect(),
    };
    let mut roster = BTreeMap::new();
    roster.insert("compositor".to_string(), "parity-compositor".to_string());
    let bad_cap = rgba8_to_capture("compositor", &cfg_hash, &comp_rgba8);
    assert!(matches!(
        judge_all_apps(
            &roster,
            &[ref_case],
            &[bad_cap],
            1.0 / 255.0 + 1e-6,
            DISPLAY_CODE_TOL,
        ),
        Err(AcceptanceError::ToleranceExceeded {
            over_limit: 1,
            max_code: 2,
            ..
        })
    ));

    // 4. Wrong view negative control: raw sRGB OETF (skipping OCIO ACES 2.0) must fail parity.
    let raw_srgb_rgba8: Vec<[u8; 4]> = linear_ref
        .iter()
        .map(|p| {
            [
                linear_to_srgb_u8(p[0]),
                linear_to_srgb_u8(p[1]),
                linear_to_srgb_u8(p[2]),
                (p[3].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        })
        .collect();
    assert!(
        verify_rgba8_parity("raw-srgb", &raw_srgb_rgba8, &ocio_ref_rgba8, MAX_CODE_DIFF).is_err(),
        "raw sRGB output must NOT pass ACES 2.0 OCIO parity"
    );
}
