use color::acceptance::{
    AcceptanceError, AppCapture, DISPLAY_CODE_TOL, REFERENCE_ABS_TOL, ReferenceCase, judge_all_apps,
};
use color::reference::{CONFIG, PATCHES, VIEW};
use std::collections::BTreeMap;

fn compare(
    width: u32,
    height: u32,
    reference_red: f32,
    tolerance: f32,
) -> Result<usize, AcceptanceError> {
    let case = ReferenceCase {
        case_id: "reordered".into(),
        width,
        height,
        config_hash: CONFIG.into(),
        view_id: VIEW.into(),
        float_rgb: vec![PATCHES[8].display_rgb, [reference_red, 0.0, 0.0]],
        code_rgb: vec![PATCHES[8].display_codes(), [0; 3]],
    };
    let app = AppCapture {
        app_id: "lit".into(),
        case_id: case.case_id.clone(),
        executable_hash: "fixture".into(),
        config_hash: case.config_hash.clone(),
        view_id: VIEW.into(),
        width,
        height,
        float_rgb: vec![[0.163751, 0.367532, 0.627893], [0.0; 3]],
        code_rgb: vec![[42, 94, 160], [0; 3]],
    };
    let roster = BTreeMap::from([(app.app_id.clone(), app.executable_hash.clone())]);
    let verdict = judge_all_apps(&roster, &[case], &[app], tolerance, DISPLAY_CODE_TOL)?;
    Ok(verdict[0].samples)
}

#[test]
fn matching_short_buffers_cannot_certify_a_full_frame() {
    assert_eq!(compare(2, 1, 0.0, REFERENCE_ABS_TOL).unwrap(), 6);
    for (width, height) in [(2, 2), (1, 1), (u32::MAX, u32::MAX)] {
        assert!(matches!(
            compare(width, height, 0.0, REFERENCE_ABS_TOL),
            Err(AcceptanceError::MalformedCapture(_))
        ));
    }
}

#[test]
fn a_nonfinite_reference_cannot_hide_an_error() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(matches!(
            compare(2, 1, value, REFERENCE_ABS_TOL),
            Err(AcceptanceError::MalformedCapture(_))
        ));
    }
}

#[test]
fn a_broken_threshold_cannot_disable_float_comparison() {
    assert!(matches!(
        compare(2, 1, 0.1, REFERENCE_ABS_TOL),
        Err(AcceptanceError::ToleranceExceeded { over_limit: 1, .. })
    ));
    for tolerance in [f32::NAN, f32::INFINITY, -0.01] {
        assert!(matches!(
            compare(2, 1, 0.1, tolerance),
            Err(AcceptanceError::MalformedCapture(_))
        ));
    }
}
