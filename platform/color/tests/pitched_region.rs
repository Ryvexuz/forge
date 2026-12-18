use color::boundary::{BoundaryError, MAX_IMAGE_HEIGHT, MAX_IMAGE_WIDTH};
use color::linear::linear_to_srgb_f32;
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::ocio_native::{loaded_bin_dir, ocio_version, resolve_ocio_bin_dir};
use color::reference::{PATCHES, Patch};
use color::service::{
    ColorPipeline, ColorPipelineBackend, ColorPipelineSpec, PixelRect, ServiceError,
};

const STRIDE: usize = 13;
const LAST: usize = 5 * STRIDE + 8;
const TILE: PixelRect = PixelRect {
    x: 2,
    y: 1,
    width: 4,
    height: 3,
};
const CORNER: PixelRect = PixelRect {
    x: 8,
    y: 5,
    width: 1,
    height: 1,
};

fn rust_view() -> ColorPipeline {
    ColorPipeline::rust_view(OcioViewConfig {
        config_id: "pitched-srgb".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::IdentityDisplaySrgb,
        exposure_stops: 0.0,
        look_lut: None,
    })
    .unwrap()
}

fn image() -> [[f32; 4]; 6 * STRIDE] {
    let mut pixels = [[0.18, 0.2, 0.8, -0.0]; 6 * STRIDE];
    for (y, row) in pixels.as_chunks_mut::<STRIDE>().0.iter_mut().enumerate() {
        row[9..].fill([f32::from_bits(0x7fc0_1000 + y as u32); 4]);
    }
    pixels[0][2] = f32::INFINITY; // Unselected logical samples are also out of scope.
    pixels
}

fn assert_bits(actual: &[[f32; 4]], expected: &[[f32; 4]]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (got, want)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(got.map(f32::to_bits), want.map(f32::to_bits), "pixel {i}");
    }
}

fn check_regions(pipeline: &ColorPipeline, check_reference: impl Fn(Patch, [f32; 4])) {
    let inputs = PATCHES.map(Patch::input);
    let packed = pipeline.transform_rgba_f32(4, 3, &inputs).unwrap();
    let mut pixels = image();
    let mut expected = pixels;
    for (row, samples) in inputs.as_chunks::<4>().0.iter().enumerate() {
        let start = (1 + row) * STRIDE + 2;
        pixels[start..start + 4].copy_from_slice(samples);
        expected[start..start + 4].copy_from_slice(&packed[row * 4..row * 4 + 4]);
    }
    pipeline
        .apply_rgba_f32_region(9, 6, STRIDE, TILE, &mut pixels)
        .unwrap();
    assert_bits(&pixels, &expected);
    for (i, patch) in PATCHES.into_iter().enumerate() {
        let got = pixels[(1 + i / 4) * STRIDE + 2 + i % 4];
        assert_eq!(got[3].to_bits(), patch.alpha.to_bits());
        check_reference(patch, got);
    }

    // The last logical pixel is accessible even without trailing padding.
    let alpha = pixels[LAST][3].to_bits();
    let corner = pipeline.transform_rgba_f32(1, 1, &[pixels[LAST]]).unwrap()[0];
    // RGB comes from the packed transform, alpha bits from the original image.
    expected[LAST][..3].copy_from_slice(&corner[..3]);
    assert_ne!(expected[LAST][0], pixels[LAST][0]);
    pipeline
        .apply_rgba_f32_region(9, 6, STRIDE, CORNER, &mut pixels[..=LAST])
        .unwrap();
    assert_eq!(pixels[LAST][3].to_bits(), alpha);
    assert_bits(&pixels, &expected);
}

#[test]
fn native_aces_matches_display_patches_and_packed_transform() {
    let spec = ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb);
    let pipeline = ColorPipeline::from_spec(&spec).unwrap();
    assert_eq!(pipeline.backend(), ColorPipelineBackend::OcioNative);
    let dir = loaded_bin_dir().unwrap();
    let version = ocio_version().unwrap();
    println!(
        "OcioNative OpenColorIO {version} loaded from {}",
        dir.display()
    );
    assert_eq!(dir, resolve_ocio_bin_dir().unwrap());
    assert!(version.starts_with("2.6."));
    check_regions(&pipeline, |patch, got| {
        assert!(patch.matches_display(got), "{patch:?} produced {got:?}");
    });
}

#[test]
fn rust_view_matches_srgb_and_packed_transform() {
    let pipeline = rust_view();
    assert_eq!(pipeline.backend(), ColorPipelineBackend::RustView);
    check_regions(&pipeline, |patch, got| {
        let expected = patch
            .linear_rgb
            .map(|v| linear_to_srgb_f32(v.clamp(0.0, 1.0)));
        assert_eq!(got[..3], expected);
    });
}

#[test]
fn bad_sample_in_last_selected_row_leaves_every_bit_untouched() {
    let pipeline = rust_view();
    let pixel = 3 * STRIDE + 5;
    for channel in 0..4 {
        let mut pixels = image();
        pixels[pixel][channel] = f32::NAN;
        let before = pixels;
        assert_eq!(
            pipeline.apply_rgba_f32_region(9, 6, STRIDE, TILE, &mut pixels),
            Err(ServiceError::Boundary(BoundaryError::NonFiniteSample {
                pixel,
                channel
            }))
        );
        assert_bits(&pixels, &before);
    }
}

#[test]
fn invalid_layout_or_rectangle_never_writes() {
    let pipeline = rust_view();
    let before = image();
    let mut pixels = before;
    let mut reject = |w, h, stride, rect, len| {
        let result = pipeline.apply_rgba_f32_region(w, h, stride, rect, &mut pixels[..len]);
        assert!(
            matches!(
                result,
                Err(ServiceError::Boundary(BoundaryError::InvalidDimensions(_)))
            ),
            "{result:?}"
        );
        assert_bits(&pixels, &before);
    };
    let len = before.len();
    reject(9, 6, STRIDE, TILE, LAST);
    reject(9, 6, 8, TILE, len);
    reject(9, 6, STRIDE, PixelRect { x: 6, ..TILE }, len);
    reject(9, 6, STRIDE, PixelRect { y: 4, ..TILE }, len);
    reject(9, 6, STRIDE, PixelRect { width: 0, ..TILE }, len);
    reject(9, 6, STRIDE, PixelRect { height: 0, ..TILE }, len);
    reject(
        9,
        6,
        STRIDE,
        PixelRect {
            x: u32::MAX,
            ..TILE
        },
        len,
    );
    reject(
        9,
        6,
        STRIDE,
        PixelRect {
            height: u32::MAX,
            ..TILE
        },
        len,
    );
    reject(9, 6, usize::MAX, TILE, len);
    reject(9, 6, usize::MAX / 5, TILE, len);
    reject(MAX_IMAGE_WIDTH + 1, 6, STRIDE, TILE, len);
    reject(9, MAX_IMAGE_HEIGHT + 1, STRIDE, TILE, len);
    reject(9, 0, STRIDE, TILE, len);
}
