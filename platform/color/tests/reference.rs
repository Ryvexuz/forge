use color::linear::linear_to_srgb_f32;
use color::ocio::WorkingSpace;
use color::ocio_lut::{
    create_aces_srgb_display_processor, create_display_view_processor, rgba32f_to_rgba8_clamped,
    srgb_rgba8_to_linear_rgba32f,
};
use color::ocio_native::{OcioNativeError, TransformDirection};
use color::reference::{CONFIG, DISPLAY, PATCHES, Patch, SOURCE, VIEW};

#[test]
fn shared_aces_view_matches_frozen_native_patches() {
    let processor = create_aces_srgb_display_processor(WorkingSpace::LinearSrgb).unwrap();
    let mut pixels = PATCHES.map(Patch::input);
    processor.apply_rgba_f32_slice(&mut pixels).unwrap();
    let codes = rgba32f_to_rgba8_clamped(&pixels);
    let mut peak = 0.0_f32;
    for ((patch, pixel), code) in PATCHES.into_iter().zip(pixels).zip(codes) {
        assert!(patch.matches_display(pixel), "{patch:?} produced {pixel:?}");
        assert_eq!(code[..3], patch.display_codes());
        assert_eq!(code[3], (patch.alpha * 255.0).round() as u8);
        for (expected, actual) in patch.display_rgb.into_iter().zip(pixel) {
            peak = peak.max((expected - actual).abs());
        }
    }
    println!("ACES patches={} max_abs={peak}", PATCHES.len());
}

#[test]
fn a_valid_but_wrong_input_space_and_corrupted_captures_fail() {
    let wrong =
        create_display_view_processor(CONFIG, "ACEScg", DISPLAY, VIEW, TransformDirection::Forward)
            .unwrap();
    let mut pixels = PATCHES.map(Patch::input);
    wrong.apply_rgba_f32_slice(&mut pixels).unwrap();
    for (patch, pixel) in PATCHES[8..].iter().zip(&pixels[8..]) {
        assert!(
            !patch.matches_display(*pixel),
            "accepted ACEScg for {patch:?}"
        );
    }

    let transparent = PATCHES[8];
    let [r, g, b] = transparent.display_rgb;
    assert!(!transparent.matches_display([0.0; 4]));
    assert!(!transparent.matches_display([r, g, b, 1.0]));
    assert!(!transparent.matches_display([r, f32::NAN, b, 0.0]));
    assert!(!transparent.matches_display([r, g, f32::INFINITY, 0.0]));
}

#[test]
fn missing_or_invalid_transforms_cannot_fall_back_to_identity() {
    let processor = |view| {
        create_display_view_processor(CONFIG, SOURCE, DISPLAY, view, TransformDirection::Forward)
    };
    let mut pixels = PATCHES.map(Patch::input);
    processor(VIEW)
        .unwrap()
        .apply_rgba_f32_slice(&mut pixels)
        .unwrap();
    assert!(
        PATCHES
            .into_iter()
            .zip(pixels)
            .all(|(patch, px)| patch.matches_display(px))
    );
    assert!(matches!(
        processor("NoSuchView"),
        Err(OcioNativeError::Ocio(_))
    ));
    assert!(matches!(
        processor(""),
        Err(OcioNativeError::InvalidArgument(_))
    ));
}

#[test]
fn srgb_import_and_export_keep_alpha_linear_across_the_transfer_knee() {
    let pixels = srgb_rgba8_to_linear_rgba32f(&[10, 11, 128, 128]).unwrap();
    let [r, g, b, a] = pixels[0];
    assert!((r - 0.00303527).abs() < 1e-7);
    assert!((g - 0.003346536).abs() < 1e-7);
    assert!((b - 0.2158605).abs() < 1e-7);
    assert_eq!(a, 128.0 / 255.0);
    assert!((linear_to_srgb_f32(0.0031308) - 0.040449936).abs() < 1e-7);
    assert!((linear_to_srgb_f32(0.18) - 0.46135613).abs() < 1e-7);
}
