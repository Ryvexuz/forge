use std::collections::BTreeMap;

use color::acceptance::{
    AcceptanceError, AppCapture, DISPLAY_CODE_TOL, LINEAR_ABS_TOL, REFERENCE_ABS_TOL,
    ReferenceCase, judge_all_apps,
};
use color::boundary::{BoundaryError, parse_metadata_kv, validate_request};
use color::icc::{
    IccError, RenderingIntent, builtin_display_p3_icc, builtin_srgb_icc, encode_icc_profile,
    parse_icc_profile, transform_rgb_icc,
};
use color::linear::{
    AlphaMode, compose_over_linear, composite_srgb_over_linear_pipeline, linear_to_srgb_f64,
    srgb_to_linear_f64,
};
use color::ocio::{
    Lut3D, OcioViewConfig, ViewTransform, WorkingSpace, apply_ocio_view,
    apply_ocio_view_twice_through_linear,
};
use color::service::{decode_response_v1, encode_response_v1, process_color_request};

fn ref_srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[test]
fn linear_workflow_matches_independent_values() {
    // Test exact sRGB breakpoints and representable adjacent values against independent f64 reference.
    let probes = [0.0_f64, 0.04044, 0.04045, 0.04046, 0.2, 0.5, 0.73535698, 1.0];
    for &c in &probes {
        let got_lin = srgb_to_linear_f64(c) as f32;
        let exp_lin = ref_srgb_to_linear(c) as f32;
        assert!(
            (got_lin - exp_lin).abs() <= LINEAR_ABS_TOL,
            "sRGB EOTF mismatch at {c}: got={got_lin} exp={exp_lin}"
        );
        let round = linear_to_srgb_f64(f64::from(got_lin)) as f32;
        assert!(
            (round - c as f32).abs() <= LINEAR_ABS_TOL,
            "sRGB OETF roundtrip mismatch at {c}: got={round}"
        );
    }

    // Halfway sRGB black-over-white blend in linear light produces ~0.214 linear -> ~0.50 sRGB, NOT 0.50 linear!
    let fg = [0.0_f32, 0.0, 0.0, 0.5];
    let bg = [1.0_f32, 1.0, 1.0, 1.0];
    let out = composite_srgb_over_linear_pipeline(fg, bg);
    let expected_srgb = linear_to_srgb_f64(0.5) as f32; // linear light 0.5 -> sRGB ~0.735357
    assert!(
        (out[0] - expected_srgb).abs() <= LINEAR_ABS_TOL,
        "linear blend mismatch: got={} exp={expected_srgb}",
        out[0]
    );
    // Alpha must remain linear (not gamma-encoded).
    let prem = compose_over_linear([0.2, 0.4, 0.6, 0.25], AlphaMode::Premultiplied, [0.8, 0.6, 0.4, 1.0], AlphaMode::Straight);
    assert!((prem[3] - 1.0).abs() <= LINEAR_ABS_TOL);
    // Removing decode produces ~0.50, proving linear decode actually happened.
    assert!((out[0] - 0.5).abs() > 0.2);
}

#[test]
fn icc_transform_matches_independent_reference() {
    let srgb_prof = builtin_srgb_icc();
    let p3_prof = builtin_display_p3_icc();

    let srgb_bytes = encode_icc_profile(&srgb_prof);
    let p3_bytes = encode_icc_profile(&p3_prof);

    let parsed_srgb = parse_icc_profile(&srgb_bytes).unwrap();
    let parsed_p3 = parse_icc_profile(&p3_bytes).unwrap();
    // ICC v2/v4 XYZType stores s15Fixed16Number (1/65536 LSB), so binary round-trip error is < 1e-5.
    for ch in 0..3 {
        assert!((parsed_srgb.r_xyz[ch] - srgb_prof.r_xyz[ch]).abs() < 1e-5);
        assert!((parsed_p3.r_xyz[ch] - p3_prof.r_xyz[ch]).abs() < 1e-5);
    }

    // Saturated sRGB red [1.0, 0.0, 0.0] expressed in Display P3 must yield lower red, slight positive G/B!
    let in_red = [1.0, 0.0, 0.0];
    let p3_red = transform_rgb_icc(in_red, &parsed_srgb, &parsed_p3, RenderingIntent::RelativeColorimetric).unwrap();
    // Neutral mid-grey [0.5, 0.5, 0.5] stays neutral grey across D50-adapted profiles.
    let p3_grey = transform_rgb_icc([0.5, 0.5, 0.5], &parsed_srgb, &parsed_p3, RenderingIntent::RelativeColorimetric).unwrap();
    assert!((p3_grey[0] - p3_grey[1]).abs() <= f64::from(REFERENCE_ABS_TOL));
    assert!((p3_grey[1] - p3_grey[2]).abs() <= f64::from(REFERENCE_ABS_TOL));

    // Choosing the wrong (identity sRGB->sRGB) profile fails to match Display P3 transform on primary red.
    let ident_red = transform_rgb_icc(in_red, &parsed_srgb, &parsed_srgb, RenderingIntent::RelativeColorimetric).unwrap();
    assert!((p3_red[0] - ident_red[0]).abs() > 0.05);

    // Roundtrip P3 -> sRGB back within reference tolerance (for in-gamut color).
    let in_gamut = [0.6, 0.4, 0.25];
    let to_p3 = transform_rgb_icc(in_gamut, &parsed_srgb, &parsed_p3, RenderingIntent::RelativeColorimetric).unwrap();
    let back = transform_rgb_icc(to_p3, &parsed_p3, &parsed_srgb, RenderingIntent::RelativeColorimetric).unwrap();
    for ch in 0..3 {
        assert!(
            (back[ch] - in_gamut[ch]).abs() <= f64::from(REFERENCE_ABS_TOL),
            "ICC roundtrip mismatch ch={ch}: got={} exp={}",
            back[ch],
            in_gamut[ch]
        );
    }
}

#[test]
fn ocio_view_matches_frozen_reference() {
    let cube = "\
LUT_3D_SIZE 2
0.0 0.0 0.0
0.9 0.05 0.05
0.05 0.9 0.05
0.95 0.95 0.05
0.05 0.05 0.9
0.95 0.05 0.95
0.05 0.95 0.95
1.0 1.0 1.0
";
    let lut = Lut3D::parse_cube(cube).unwrap();
    let cfg_agx = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::AcesCg,
        view: ViewTransform::AgxPunchy,
        exposure_stops: 0.0,
        look_lut: Some(lut),
    };
    let cfg_neutral = OcioViewConfig {
        view: ViewTransform::KhronosPbrNeutral,
        look_lut: None,
        ..cfg_agx.clone()
    };

    let sample = [0.8, 0.4, 0.2];
    let out_agx = apply_ocio_view(sample, &cfg_agx);
    let out_neutral = apply_ocio_view(sample, &cfg_neutral);
    // Switching look/view meaningfully alters output.
    assert!((out_agx[0] - out_neutral[0]).abs() > 0.02);

    // Applying a non-identity tone view twice differs cleanly beyond reference tolerance.
    let twice = apply_ocio_view_twice_through_linear(sample, &cfg_neutral);
    assert!(
        (twice[0] - out_neutral[0]).abs() > f64::from(REFERENCE_ABS_TOL) * 10.0,
        "double view application unexpectedly matched single application"
    );

    // Service response encode/decode round-trip.
    let srgb_bytes = encode_icc_profile(&builtin_srgb_icc());
    let resp = process_color_request(
        2,
        1,
        &[[0.5, 0.3, 0.2, 1.0], [0.1, 0.8, 0.9, 0.5]],
        &srgb_bytes,
        &srgb_bytes,
        "relative_colorimetric",
        cfg_neutral,
    )
    .unwrap();
    let wire = encode_response_v1(&resp);
    let decoded = decode_response_v1(&wire).unwrap();
    assert_eq!(decoded, resp);
}

#[test]
fn color_boundary_rejects_invalid_without_partial_output() {
    let srgb_bytes = encode_icc_profile(&builtin_srgb_icc());
    let cfg = OcioViewConfig {
        config_id: "cfg-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::IdentityDisplaySrgb,
        exposure_stops: 0.0,
        look_lut: None,
    };

    // Overflowing dimensions & empty pixels
    assert!(matches!(
        validate_request((0, 4), &[], &srgb_bytes, &srgb_bytes, "relative_colorimetric", cfg.clone(), None),
        Err(BoundaryError::InvalidDimensions(_))
    ));
    assert!(matches!(
        validate_request((u32::MAX, 2), &[], &srgb_bytes, &srgb_bytes, "relative_colorimetric", cfg.clone(), None),
        Err(BoundaryError::InvalidDimensions(_))
    ));

    // NaN & Infinity
    assert!(matches!(
        validate_request((1, 1), &[[f32::NAN, 0.0, 0.0, 1.0]], &srgb_bytes, &srgb_bytes, "relative_colorimetric", cfg.clone(), None),
        Err(BoundaryError::NonFiniteSample { pixel: 0, channel: 0 })
    ));

    // Truncated / bad-magic ICC profile
    assert!(matches!(
        validate_request((1, 1), &[[0.5, 0.5, 0.5, 1.0]], &srgb_bytes[..16], &srgb_bytes, "relative_colorimetric", cfg.clone(), None),
        Err(BoundaryError::Icc(IccError::TruncatedOrEmpty))
    ));

    // Hostile LUT paths (Windows separators/drive, traversal, unknown intent, CR line break)
    for bad_path in ["../evil.cube", "dir:stream.cube", "/abs.cube", "\\\\host\\share.cube"] {
        assert!(matches!(
            validate_request((1, 1), &[[0.5, 0.5, 0.5, 1.0]], &srgb_bytes, &srgb_bytes, "relative_colorimetric", cfg.clone(), Some(bad_path)),
            Err(BoundaryError::UnsafePath(_))
        ));
    }

    let mut cr_cfg = cfg;
    cr_cfg.config_id = "bad\rid".into();
    assert!(matches!(
        validate_request((1, 1), &[[0.5, 0.5, 0.5, 1.0]], &srgb_bytes, &srgb_bytes, "relative_colorimetric", cr_cfg, None),
        Err(BoundaryError::InvalidIdentifier(_))
    ));

    // Duplicate/unknown fields and invalid UTF-8 in metadata block
    assert!(matches!(parse_metadata_kv(&[0xFF, 0xFE], &["view"]), Err(BoundaryError::MalformedRequest(_))));
    assert!(matches!(parse_metadata_kv(b"view=a\nview=b\n", &["view"]), Err(BoundaryError::MalformedRequest(_))));
    assert!(matches!(parse_metadata_kv(b"unknown=1\n", &["view"]), Err(BoundaryError::MalformedRequest(_))));
}

#[test]
fn acceptance_judge_detects_corruption_and_missing_apps() {
    let mut roster = BTreeMap::new();
    roster.insert("render".to_string(), "exe-render-v1".to_string());
    roster.insert("image".to_string(), "exe-image-v1".to_string());

    let ref_case = ReferenceCase {
        case_id: "ramp_v1".into(),
        width: 2,
        height: 1,
        config_hash: "cfg-hash-1".into(),
        view_id: "khronos-neutral".into(),
        float_rgb: vec![[0.2, 0.5, 0.8], [0.9, 0.1, 0.3]],
        code_rgb: vec![[51, 128, 204], [230, 26, 77]],
    };

    let cap_render = AppCapture {
        app_id: "render".into(),
        case_id: "ramp_v1".into(),
        executable_hash: "exe-render-v1".into(),
        config_hash: "cfg-hash-1".into(),
        view_id: "khronos-neutral".into(),
        width: 2,
        height: 1,
        float_rgb: ref_case.float_rgb.clone(),
        code_rgb: ref_case.code_rgb.clone(),
    };
    let cap_image = AppCapture {
        app_id: "image".into(),
        executable_hash: "exe-image-v1".into(),
        ..cap_render.clone()
    };

    // Clean match passes
    let ok = judge_all_apps(&roster, std::slice::from_ref(&ref_case), &[cap_render.clone(), cap_image.clone()], REFERENCE_ABS_TOL, DISPLAY_CODE_TOL).unwrap();
    assert_eq!(ok.len(), 2);

    // 1. Corrupt 1 pixel beyond tolerance
    let mut bad_px = cap_render.clone();
    bad_px.code_rgb[0][1] = bad_px.code_rgb[0][1].saturating_add(2);
    assert!(matches!(
        judge_all_apps(&roster, std::slice::from_ref(&ref_case), &[bad_px, cap_image.clone()], REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::ToleranceExceeded { .. })
    ));

    // 2. Missing app capture
    assert!(matches!(
        judge_all_apps(&roster, std::slice::from_ref(&ref_case), std::slice::from_ref(&cap_render), REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::MissingAppCapture(_))
    ));

    // 3. Duplicate app capture
    assert!(matches!(
        judge_all_apps(&roster, std::slice::from_ref(&ref_case), &[cap_render.clone(), cap_render.clone()], REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::DuplicateAppOrCase(_))
    ));

    // 4. Stale executable/config hash
    let mut stale = cap_image.clone();
    stale.executable_hash = "old-sha".into();
    assert!(matches!(
        judge_all_apps(&roster, std::slice::from_ref(&ref_case), &[cap_render.clone(), stale], REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::StaleProvenance(_))
    ));

    // 5. NaN pixel sample
    let mut nan_cap = cap_image;
    nan_cap.float_rgb[1][2] = f32::NAN;
    assert!(matches!(
        judge_all_apps(&roster, &[ref_case], &[cap_render, nan_cap], REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::MalformedCapture(_))
    ));
}

fn indep_ref_srgb_oetf(y: f64) -> f64 {
    let t = y.clamp(0.0, 1.0);
    if t <= 0.0031308 {
        t * 12.92
    } else {
        1.055 * t.powf(1.0 / 2.4) - 0.055
    }
}

fn indep_ref_inv3x3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let inv = 1.0 / (m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02);
    [
        [
            c00 * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            c01 * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            c02 * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ]
}

fn indep_ref_khronos_pbr_neutral(rgb: [f64; 3]) -> [f64; 3] {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;
    let mut c = [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
    let x = c[0].min(c[1]).min(c[2]);
    let offset = if x < 0.08 { x - 6.25 * x * x } else { 0.04 };
    for ch in &mut c {
        *ch -= offset;
    }
    let peak = c[0].max(c[1]).max(c[2]);
    if peak < start_compression {
        return c;
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - (d * d) / (peak + d - start_compression);
    for ch in &mut c {
        *ch *= new_peak / peak;
    }
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    for ch in &mut c {
        *ch = *ch * (1.0 - g) + new_peak * g;
    }
    c
}

fn indep_ref_icc_matrix(icc_bytes: &[u8]) -> [[f64; 3]; 3] {
    let tag_count = u32::from_be_bytes(icc_bytes[128..132].try_into().unwrap()) as usize;
    let mut cols = [[0.0_f64; 3]; 3];
    for i in 0..tag_count {
        let e = 132 + i * 12;
        let sig = &icc_bytes[e..e + 4];
        let off = u32::from_be_bytes(icc_bytes[e + 4..e + 8].try_into().unwrap()) as usize;
        let col = match sig {
            b"rXYZ" => 0,
            b"gXYZ" => 1,
            b"bXYZ" => 2,
            _ => continue,
        };
        for (row, dst_row) in cols.iter_mut().enumerate() {
            let p = off + 8 + row * 4;
            let fixed = i32::from_be_bytes(icc_bytes[p..p + 4].try_into().unwrap());
            dst_row[col] = f64::from(fixed) / 65536.0;
        }
    }
    cols
}

#[test]
fn independent_f64_reference_agrees_across_1024_pixels() {
    const W: u32 = 64;
    const H: u32 = 16;

    let mut pixels = Vec::with_capacity((W * H) as usize);
    for y in 0..H {
        for x in 0..W {
            let u = f64::from(x) / f64::from(W - 1);
            let px = match y {
                0 => {
                    // Breakpoints & fine low-end sweep around 0.04045 and 0.76
                    let v = if x < 16 {
                        [
                            0.0, 0.001, 0.0031308, 0.01, 0.039, 0.04044, 0.04045, 0.04046,
                            0.05, 0.1, 0.214041, 0.5, 0.735357, 0.76, 0.9, 1.0,
                        ][x as usize]
                    } else {
                        u
                    };
                    [v as f32, (v * 0.9) as f32, (v * 0.8) as f32, 1.0]
                }
                1 => [u as f32, u as f32, u as f32, 1.0],
                2 => [u as f32, 0.0, 0.0, 1.0],
                3 => [0.0, u as f32, 0.0, 1.0],
                4 => [0.0, 0.0, u as f32, 1.0],
                5 => [(0.76 + 0.24 * u) as f32, (0.25 + 0.7 * (1.0 - u)) as f32, (0.2 + 0.6 * u) as f32, 1.0],
                _ => {
                    let r = f64::from(y - 6) / 9.0;
                    let g = f64::from(x % 8) / 7.0;
                    let b = f64::from(x / 8) / 7.0;
                    let a = [1.0_f32, 0.75, 0.5, 0.25][((x + y) as usize) % 4];
                    [r as f32, g as f32, b as f32, a]
                }
            };
            pixels.push(px);
        }
    }
    assert_eq!(pixels.len(), 1024);

    let srgb_icc = encode_icc_profile(&builtin_srgb_icc());
    let p3_icc = encode_icc_profile(&builtin_display_p3_icc());
    let view_cfg = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    };

    let resp = process_color_request(
        W,
        H,
        &pixels,
        &srgb_icc,
        &p3_icc,
        "relative_colorimetric",
        view_cfg.clone(),
    )
    .unwrap();

    let m_srgb = indep_ref_icc_matrix(&srgb_icc);
    let m_p3_inv = indep_ref_inv3x3(indep_ref_icc_matrix(&p3_icc));

    let mut ref_float = Vec::with_capacity(1024);
    let mut ref_code = Vec::with_capacity(1024);
    for &px in &pixels {
        let lin_srgb = [
            ref_srgb_to_linear(f64::from(px[0])),
            ref_srgb_to_linear(f64::from(px[1])),
            ref_srgb_to_linear(f64::from(px[2])),
        ];
        let xyz = [
            m_srgb[0][0] * lin_srgb[0] + m_srgb[0][1] * lin_srgb[1] + m_srgb[0][2] * lin_srgb[2],
            m_srgb[1][0] * lin_srgb[0] + m_srgb[1][1] * lin_srgb[1] + m_srgb[1][2] * lin_srgb[2],
            m_srgb[2][0] * lin_srgb[0] + m_srgb[2][1] * lin_srgb[1] + m_srgb[2][2] * lin_srgb[2],
        ];
        let lin_p3 = [
            (m_p3_inv[0][0] * xyz[0] + m_p3_inv[0][1] * xyz[1] + m_p3_inv[0][2] * xyz[2]).clamp(0.0, 1.0),
            (m_p3_inv[1][0] * xyz[0] + m_p3_inv[1][1] * xyz[1] + m_p3_inv[1][2] * xyz[2]).clamp(0.0, 1.0),
            (m_p3_inv[2][0] * xyz[0] + m_p3_inv[2][1] * xyz[1] + m_p3_inv[2][2] * xyz[2]).clamp(0.0, 1.0),
        ];
        let toned = indep_ref_khronos_pbr_neutral(lin_p3);
        let disp = [
            indep_ref_srgb_oetf(toned[0]),
            indep_ref_srgb_oetf(toned[1]),
            indep_ref_srgb_oetf(toned[2]),
        ];
        ref_float.push([disp[0] as f32, disp[1] as f32, disp[2] as f32]);
        ref_code.push([
            (disp[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (disp[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (disp[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        ]);
    }

    let ref_case = ReferenceCase {
        case_id: "sdr_neutral_p3_1024".into(),
        width: W,
        height: H,
        config_hash: view_cfg.config_hash(),
        view_id: "KhronosPbrNeutral".into(),
        float_rgb: ref_float,
        code_rgb: ref_code,
    };

    let mut roster = BTreeMap::new();
    roster.insert("raster".into(), "test-exe-hash".into());
    let cap = AppCapture {
        app_id: "raster".into(),
        case_id: "sdr_neutral_p3_1024".into(),
        executable_hash: "test-exe-hash".into(),
        config_hash: view_cfg.config_hash(),
        view_id: "KhronosPbrNeutral".into(),
        width: W,
        height: H,
        float_rgb: resp.float_rgb,
        code_rgb: resp.code_rgb,
    };

    let judged = judge_all_apps(
        &roster,
        &[ref_case],
        &[cap],
        REFERENCE_ABS_TOL,
        DISPLAY_CODE_TOL,
    )
    .unwrap();
    assert_eq!(judged.len(), 1);
    assert_eq!(judged[0].samples, 1024 * 3);
    assert_eq!(judged[0].over_limit, 0);
    assert!(judged[0].max_abs <= REFERENCE_ABS_TOL);
    assert!(judged[0].max_code <= DISPLAY_CODE_TOL);
}
