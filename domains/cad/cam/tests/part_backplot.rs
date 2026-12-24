//! Offline checks on synthetic solids. These do not establish machine readiness.

use brep_kernel::occt_native::OcctShape;
use cam::{BrepCamOptions, CamError, extract_cam_plan_from_occt};

#[test]
fn occt_unreachable_stepover_is_an_input_error() {
    let part = OcctShape::box_mm(48.0, 32.0, 8.0).unwrap();
    for diameter in [0.125, f64::MIN_POSITIVE] {
        let options = BrepCamOptions {
            tool_diameter_mm: Some(diameter),
            ..Default::default()
        };
        assert!(matches!(
            extract_cam_plan_from_occt(&part, &options),
            Err(CamError::InvalidInput { context, .. }) if context == "CuttingParams::stepover_mm"
        ));
    }

    let at_floor = BrepCamOptions {
        tool_diameter_mm: Some(0.25),
        top_stock_allowance_mm: 0.0,
        ..Default::default()
    };
    let plan = extract_cam_plan_from_occt(&part, &at_floor).unwrap();
    assert_eq!(plan.params.stepover_mm, 0.25);
}
