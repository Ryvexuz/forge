use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::sync::Arc;

use compositor::{
    ImageError, ImageRgba, SourceLibrary, apply_gaussian_blur, decode_exr, encode_exr,
    eval_document_image, open_compositor_document, open_compositor_document_with_sources,
    place_straight_exr_layer,
};
use foundation::f16::f32_to_f16;
use mediaio::exr::{
    self, ExrBounds, ExrChannel, ExrCompression, ExrImage, ExrLayer, ExrLayout, ExrSamples,
};
use mediaio::limits::DecodeLimits;

const LIMITS: DecodeLimits = DecodeLimits::standard_4k();

fn beauty_pixel(x: usize, y: usize) -> [f32; 4] {
    [
        2.0 + x as f32 / 16.0,
        y as f32 / 16.0,
        -0.125,
        if (x + y).is_multiple_of(3) {
            0.25
        } else {
            0.75
        },
    ]
}

fn multipart() -> ExrImage {
    let pixels: Vec<_> = (0..17 * 11).map(|i| beauty_pixel(i % 17, i / 17)).collect();
    let rgb = |name: &str, c: usize| ExrChannel {
        name: name.into(),
        samples: ExrSamples::F32Bits(pixels.iter().map(|p| p[c].to_bits()).collect()),
    };
    let depth = ExrLayer {
        name: Some("depth".into()),
        data_position: (0, 0),
        width: 17,
        height: 11,
        compression: ExrCompression::Zip16,
        layout: ExrLayout::Scanlines,
        channels: vec![ExrChannel {
            name: "Z".into(),
            samples: ExrSamples::F32Bits(vec![10.0_f32.to_bits(); pixels.len()]),
        }],
    };
    let beauty = ExrLayer {
        name: Some("beauty".into()),
        data_position: (2, 3),
        channels: vec![
            rgb("R", 0),
            rgb("G", 1),
            rgb("B", 2),
            ExrChannel {
                name: "A".into(),
                samples: ExrSamples::F16Bits(pixels.iter().map(|p| f32_to_f16(p[3])).collect()),
            },
        ],
        ..depth
    };
    ExrImage {
        display_window: ExrBounds {
            min_x: -4,
            min_y: -2,
            width: 32,
            height: 24,
        },
        layers: vec![depth, beauty],
    }
}

fn save_and_reopen(name: &str, bytes: &[u8]) -> Vec<u8> {
    let path = std::env::temp_dir().join(format!("forge-{}-{name}", std::process::id()));
    fs::File::create_new(&path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
    let saved = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    saved
}

fn assert_pixels(actual: &ImageRgba, expected: &ImageRgba) {
    assert_eq!(
        (actual.width, actual.height),
        (expected.width, expected.height)
    );
    assert_eq!(actual.pixels.len(), expected.pixels.len());
    for (i, (&a, &b)) in actual.pixels.iter().zip(&expected.pixels).enumerate() {
        assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "pixel {i}");
    }
}

#[test]
fn multipart_beauty_survives_saved_reference_graph_and_lossless_exr() {
    let bytes = save_and_reopen("passes.exr", &exr::encode_exr(&multipart()).unwrap());
    let decoded = exr::decode_exr(&bytes, &LIMITS).unwrap();
    assert_eq!(decoded.layers.len(), 2);
    assert_eq!(decoded.layers[0].name.as_deref(), Some("depth"));
    assert_eq!(decoded.layers[1].name.as_deref(), Some("beauty"));
    assert!(
        decoded.layers[1]
            .channels
            .iter()
            .any(|c| c.name == "A" && matches!(c.samples, ExrSamples::F16Bits(_)))
    );
    // The original decoder still requests RGB from the first (depth-only) part.
    assert!(matches!(decode_exr(&bytes), Err(ImageError::CorruptExr(_))));

    let placed = place_straight_exr_layer(&decoded, "beauty", &LIMITS).unwrap();
    assert_eq!(placed.get(6, 5), [2.0, 0.0, -0.125, 0.25]);
    assert_eq!(placed.get(22, 15), [3.0, 0.625, -0.125, 0.75]);
    for (x, y) in [(5, 5), (6, 4), (23, 15), (22, 16)] {
        assert_eq!(placed.get(x, y), [0.0; 4]);
    }
    let mut reference = ImageRgba::filled(32, 24, 32, [0.0; 4]).unwrap();
    for y in 0..11 {
        for x in 0..17 {
            reference.pixels[(y + 5) * 32 + x + 6] = beauty_pixel(x, y);
        }
    }
    assert_pixels(&placed, &reference);

    let graph = "schema=1
kind=graph
nodes
1,comp.source,0,0,width=32;height=24;encoding=ref;data=beauty
2,comp.gaussian_blur,240,0,sigma_x=1.5;sigma_y=1
edges
1.out,2.in
";
    let saved = open_compositor_document(graph).unwrap().write().unwrap();
    let text = save_and_reopen("blur.bsg", saved.as_bytes());
    let sources: SourceLibrary = Arc::new(BTreeMap::from([("beauty".into(), placed)]));
    let mut doc =
        open_compositor_document_with_sources(std::str::from_utf8(&text).unwrap(), sources)
            .unwrap();
    let output = eval_document_image(&mut doc, 2).unwrap();
    let expected = apply_gaussian_blur(&reference, 1.5, 1.0).unwrap();
    assert!(output.get(5, 5)[3] > 0.0);
    assert_pixels(&output, &expected);
    let rendered = save_and_reopen("render.exr", &encode_exr(&output).unwrap());
    assert_pixels(&decode_exr(&rendered).unwrap(), &output);
}

#[test]
fn default_decoder_keeps_first_layer_local_even_with_an_offset() {
    let mut exr = multipart();
    exr.layers.swap(0, 1);
    let local = decode_exr(&exr::encode_exr(&exr).unwrap()).unwrap();
    assert_eq!((local.width, local.height), (17, 11));
    assert_eq!(local.get(0, 0), beauty_pixel(0, 0));
    assert_eq!(local.get(16, 10), beauty_pixel(16, 10));
}

#[test]
fn rgb_only_is_opaque_only_inside_the_clipped_data_window() {
    let mut exr = multipart();
    exr.layers[1].channels.pop();
    exr.layers[1].data_position = (-6, -5);
    let bytes = exr::encode_exr(&exr).unwrap();
    let decoded = exr::decode_exr(&bytes, &LIMITS).unwrap();
    let placed = place_straight_exr_layer(&decoded, "beauty", &LIMITS).unwrap();
    for y in 0..24 {
        for x in 0..32 {
            let expected = if x < 15 && y < 8 {
                let [r, g, b, _] = beauty_pixel(x + 2, y + 3);
                [r, g, b, 1.0]
            } else {
                [0.0; 4]
            };
            assert_eq!(placed.get(x, y), expected);
        }
    }

    exr.layers[1].data_position = (27, 21);
    let placed = place_straight_exr_layer(&exr, "beauty", &LIMITS).unwrap();
    assert_eq!(placed.get(31, 23), [2.0, 0.0, -0.125, 1.0]);
    assert_eq!(placed.pixels.iter().filter(|p| p[3] != 0.0).count(), 1);

    exr.display_window.min_x = i32::MIN;
    exr.layers[1].data_position = (i32::MAX, 0);
    let placed = place_straight_exr_layer(&exr, "beauty", &LIMITS).unwrap();
    assert!(placed.pixels.iter().all(|p| *p == [0.0; 4]));
}

#[test]
fn requires_one_exact_layer_and_float_rgb_with_optional_float_alpha() {
    let mut exr = multipart();
    for name in ["Beauty", "missing", "depth"] {
        assert!(matches!(
            place_straight_exr_layer(&exr, name, &LIMITS),
            Err(ImageError::CorruptExr(_))
        ));
    }
    exr.layers.push(exr.layers[1].clone());
    assert!(matches!(
        place_straight_exr_layer(&exr, "beauty", &LIMITS),
        Err(ImageError::CorruptExr(_))
    ));

    for index in 0..4 {
        let mut exr = multipart();
        exr.layers[1].channels[index].samples = ExrSamples::U32(vec![0; 17 * 11]);
        assert!(matches!(
            place_straight_exr_layer(&exr, "beauty", &LIMITS),
            Err(ImageError::CorruptExr(_))
        ));
        exr.layers[1].channels[index].samples = ExrSamples::F16Bits(vec![0; 17 * 11 - 1]);
        assert_eq!(
            place_straight_exr_layer(&exr, "beauty", &LIMITS),
            Err(ImageError::BufferMismatch)
        );
    }
}

#[test]
fn rejects_invalid_samples_even_outside_the_display() {
    let mut exr = multipart();
    exr.layers[1].data_position = (-5, -2);
    for bad in [f32::NAN, f32::INFINITY] {
        let mut bits = vec![0; 17 * 11];
        bits[0] = bad.to_bits();
        exr.layers[1].channels[0].samples = ExrSamples::F32Bits(bits);
        assert_eq!(
            place_straight_exr_layer(&exr, "beauty", &LIMITS),
            Err(ImageError::InvalidValue)
        );
    }
    let mut exr = multipart();
    for bad in [f32::NEG_INFINITY, -0.25, 1.5] {
        exr.layers[1].channels[3].samples = ExrSamples::F16Bits(vec![f32_to_f16(bad); 17 * 11]);
        assert_eq!(
            place_straight_exr_layer(&exr, "beauty", &LIMITS),
            Err(ImageError::InvalidValue)
        );
    }
}

#[test]
fn checks_both_windows_and_display_rgba_bytes_before_allocation() {
    let mut exr = multipart();
    let mut limits = DecodeLimits {
        max_bytes: 32 * 24 * 16,
        ..LIMITS
    };
    place_straight_exr_layer(&exr, "beauty", &limits).unwrap();
    limits.max_bytes -= 1;
    assert!(place_straight_exr_layer(&exr, "beauty", &limits).is_err());
    exr.display_window.width = u32::MAX;
    exr.display_window.height = u32::MAX;
    assert!(place_straight_exr_layer(&exr, "beauty", &LIMITS).is_err());
    exr.display_window.width = 0;
    exr.display_window.height = 24;
    assert!(place_straight_exr_layer(&exr, "beauty", &LIMITS).is_err());

    let mut exr = multipart();
    exr.layers[1].height = 0;
    assert!(place_straight_exr_layer(&exr, "beauty", &LIMITS).is_err());
}
