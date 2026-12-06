//! Acceptance verifier and self-check runner for `color` (Node 1.11 cm7 / self-check).

use std::collections::BTreeMap;
use std::process::ExitCode;

use color::acceptance::{
    AcceptanceError, AppCapture, DISPLAY_CODE_TOL, REFERENCE_ABS_TOL, ReferenceCase,
    digest_float_rgb, judge_all_apps,
};
use color::icc::{builtin_display_p3_icc, builtin_srgb_icc, encode_icc_profile};
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::service::{decode_response_v1, encode_response_v1, process_color_request};

fn run_self_check() -> Result<(), String> {
    let srgb = encode_icc_profile(&builtin_srgb_icc());
    let p3 = encode_icc_profile(&builtin_display_p3_icc());
    let view_cfg = OcioViewConfig {
        config_id: "broadsword-sdr-v1".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::KhronosPbrNeutral,
        exposure_stops: 0.0,
        look_lut: None,
    };
    let pixels = vec![
        [0.0_f32, 0.0, 0.0, 1.0],
        [0.2, 0.4, 0.6, 1.0],
        [0.5, 0.5, 0.5, 0.5],
        [0.95, 0.25, 0.15, 1.0],
    ];
    let resp = process_color_request(
        4,
        1,
        &pixels,
        &srgb,
        &p3,
        "relative_colorimetric",
        view_cfg.clone(),
    )
    .map_err(|e| e.to_string())?;
    let wire = encode_response_v1(&resp);
    let back = decode_response_v1(&wire).map_err(|e| e.to_string())?;
    if back != resp {
        return Err("BWCOL_v1 service round-trip mismatch".into());
    }

    let cfg_hash = view_cfg.config_hash();
    let ref_case = ReferenceCase {
        case_id: "sdr_neutral_p3".into(),
        width: 4,
        height: 1,
        config_hash: cfg_hash.clone(),
        view_id: "KhronosPbrNeutral".into(),
        float_rgb: resp.float_rgb.clone(),
        code_rgb: resp.code_rgb.clone(),
    };

    let mut roster = BTreeMap::new();
    roster.insert("render".into(), "hash-render-bin".into());
    roster.insert("image".into(), "hash-image-bin".into());

    let captures = vec![
        AppCapture {
            app_id: "render".into(),
            case_id: "sdr_neutral_p3".into(),
            executable_hash: "hash-render-bin".into(),
            config_hash: cfg_hash.clone(),
            view_id: "KhronosPbrNeutral".into(),
            width: 4,
            height: 1,
            float_rgb: resp.float_rgb.clone(),
            code_rgb: resp.code_rgb.clone(),
        },
        AppCapture {
            app_id: "image".into(),
            case_id: "sdr_neutral_p3".into(),
            executable_hash: "hash-image-bin".into(),
            config_hash: cfg_hash,
            view_id: "KhronosPbrNeutral".into(),
            width: 4,
            height: 1,
            float_rgb: resp.float_rgb.clone(),
            code_rgb: resp.code_rgb.clone(),
        },
    ];
    let judged = judge_all_apps(
        &roster,
        std::slice::from_ref(&ref_case),
        &captures,
        REFERENCE_ABS_TOL,
        DISPLAY_CODE_TOL,
    )
    .map_err(|e| e.to_string())?;

    for j in &judged {
        println!(
            "app={} case={} samples={} max_abs={:.6} max_code={} over_limit={}",
            j.app_id, j.case_id, j.samples, j.max_abs, j.max_code, j.over_limit
        );
    }

    // Negative control: 1 corrupted pixel must be rejected.
    let mut corrupted = captures;
    corrupted[0].float_rgb[0][0] += 0.01;
    if !matches!(
        judge_all_apps(&roster, &[ref_case], &corrupted, REFERENCE_ABS_TOL, DISPLAY_CODE_TOL),
        Err(AcceptanceError::ToleranceExceeded { .. })
    ) {
        return Err("negative control failed to reject corrupted sample".into());
    }

    println!("output_sha256={}", digest_float_rgb(&resp.float_rgb));
    Ok(())
}

fn main() -> ExitCode {
    let mut it = std::env::args().skip(1);
    let mut suite = None;
    while let Some(arg) = it.next() {
        if arg == "--suite" {
            suite = it.next();
        } else {
            eprintln!("acceptance: unknown flag `{arg}`");
            return ExitCode::from(2);
        }
    }

    match suite.as_deref() {
        Some("self-check") => match run_self_check() {
            Ok(()) => {
                println!("color_acceptance: PASS suite=self-check");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("color_acceptance: FAIL {e}");
                ExitCode::from(1)
            }
        },
        Some("all-apps") => {
            eprintln!("color_acceptance: FAIL all-apps requires consumer captures (not staged yet)");
            ExitCode::from(1)
        }
        _ => {
            eprintln!("usage: acceptance --suite <self-check|all-apps>");
            ExitCode::from(2)
        }
    }
}
