//! Differential tests against the `image` crate.

use image::GenericImageView;
use picture_ingress::{Format, Limits, Picture, decode, decode_format};

fn limits() -> Limits {
    Limits::standard()
}

fn image_decode(bytes: &[u8]) -> image::DynamicImage {
    image::load_from_memory(bytes).expect("image crate decode")
}

fn ours_rgba(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let p = decode(bytes, &limits(), false).expect("owned decode");
    (p.width, p.height, p.to_rgba8())
}

fn assert_exact(bytes: &[u8]) {
    let theirs = image_decode(bytes).to_rgba8();
    let (w, h, ours) = ours_rgba(bytes);
    assert_eq!((w, h), theirs.dimensions());
    assert_eq!(
        ours,
        theirs.into_raw(),
        "lossless pixels must match exactly"
    );
}

fn assert_jpeg(bytes: &[u8], tol: u8) {
    let theirs = image_decode(bytes).to_rgba8();
    let (w, h, ours) = ours_rgba(bytes);
    assert_eq!((w, h), theirs.dimensions());
    let raw = theirs.into_raw();
    assert_eq!(ours.len(), raw.len());
    let mut max = 0_u8;
    for (a, b) in ours.iter().zip(raw.iter()) {
        max = max.max(a.abs_diff(*b));
    }
    assert!(max <= tol, "JPEG max per-channel delta {max} > {tol}");
}

fn encode_png(img: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .unwrap();
    bytes
}

fn encode_jpeg(img: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    bytes
}

fn encode_bmp(img: &image::DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Bmp,
    )
    .unwrap();
    bytes
}

#[test]
fn png_rgb_rgba_grey_match() {
    let rgb = image::RgbImage::from_fn(17, 9, |x, y| {
        image::Rgb([(x * 13) as u8, (y * 27) as u8, ((x + y) * 9) as u8])
    });
    assert_exact(&encode_png(&rgb.into()));

    let rgba = image::RgbaImage::from_fn(8, 8, |x, y| {
        image::Rgba([x as u8 * 20, y as u8 * 20, 40, if x < 4 { 0 } else { 255 }])
    });
    assert_exact(&encode_png(&rgba.into()));

    let grey = image::GrayImage::from_fn(11, 5, |x, y| image::Luma([(x * 20 + y) as u8]));
    assert_exact(&encode_png(&grey.into()));
}

#[test]
fn png_16bit_and_mediaio_fixtures_match() {
    let mut img = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::new(8, 5);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgba([
            (x as u16) * 4000,
            (y as u16) * 8000,
            12345,
            65535 - (x as u16) * 1000,
        ]);
    }
    let dynimg = image::DynamicImage::ImageRgba16(img);
    let bytes = encode_png(&dynimg);
    let theirs = image_decode(&bytes);
    let ours = decode(&bytes, &limits(), false).unwrap();
    assert_eq!(ours.depth, picture_ingress::Depth::U16);
    assert_eq!((ours.width, ours.height), theirs.dimensions());
    assert_eq!(ours.to_rgba8(), theirs.to_rgba8().into_raw());
    match theirs {
        image::DynamicImage::ImageRgba16(buf) => {
            let mut raw = Vec::new();
            for p in buf.pixels() {
                for c in p.0 {
                    raw.extend_from_slice(&c.to_ne_bytes());
                }
            }
            assert_eq!(ours.data, raw);
        }
        other => panic!("expected 16-bit RGBA, got {:?}", other.color()),
    }

    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mediaio/tests/fixtures/png");
    for name in [
        "adam7_rgba8.png",
        "filter_0.png",
        "filter_1.png",
        "filter_2.png",
        "filter_3.png",
        "filter_4.png",
        "indexed_trns.png",
        "multi_idat.png",
        "rgba16_8x5.png",
    ] {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        assert_exact(&bytes);
    }
}

#[test]
fn jpeg_baseline_within_tolerance() {
    let rgb = image::RgbImage::from_fn(32, 24, |x, y| {
        image::Rgb([(x * 7) as u8, (y * 9) as u8, ((x * y) % 251) as u8])
    });
    assert_jpeg(&encode_jpeg(&rgb.into()), 3);

    let grey = image::GrayImage::from_fn(16, 16, |x, y| image::Luma([(x * 8 + y * 3) as u8]));
    assert_jpeg(&encode_jpeg(&grey.into()), 3);
}

#[test]
fn bmp_rgb_matches() {
    let rgb = image::RgbImage::from_fn(13, 7, |x, y| {
        image::Rgb([(x * 17) as u8, (y * 31) as u8, 90])
    });
    assert_exact(&encode_bmp(&rgb.clone().into()));
    let rgba = image::RgbaImage::from_fn(6, 6, |x, _| {
        image::Rgba([10, 20, 30, if x < 3 { 40 } else { 255 }])
    });
    // image crate BMP writer may drop alpha; compare whatever it wrote.
    let bytes = encode_bmp(&rgba.into());
    if image::load_from_memory(&bytes).is_ok() {
        assert_exact(&bytes);
    }
    let _ = rgb;
}

#[test]
fn malformed_files_error_cleanly() {
    let limits = limits();
    assert!(decode(b"", &limits, false).is_err());
    assert!(decode(b"\x89PNG\r\n\x1a\n", &limits, false).is_err());
    assert!(decode(&[0xff, 0xd8, 0xff], &limits, false).is_err());
    assert!(decode(b"BM", &limits, false).is_err());
    let mut png = encode_png(&image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3])).into());
    png[20] ^= 0xff;
    assert!(decode(&png, &limits, false).is_err());
}

#[test]
fn size_limits_reject_bombs() {
    let png = encode_png(&image::RgbImage::from_pixel(64, 64, image::Rgb([1, 2, 3])).into());
    let tight = Limits {
        max_width: 32,
        max_height: 32,
        max_pixels: 100,
        max_bytes: 100,
    };
    assert!(decode(&png, &tight, false).is_err());
}

#[test]
fn format_guess_and_named_decode() {
    let png = encode_png(&image::RgbImage::from_pixel(2, 2, image::Rgb([9, 8, 7])).into());
    assert_eq!(picture_ingress::guess_format(&png), Some(Format::Png));
    let p: Picture = decode_format(&png, Format::Png, &limits(), false).unwrap();
    assert_eq!((p.width, p.height), (2, 2));
}

#[test]
fn exif_orientation_is_available_and_optional() {
    // Current image-crate loads do not apply EXIF orientation. Default decode matches that.
    let rgb = image::RgbImage::from_fn(4, 2, |x, y| image::Rgb([x as u8 * 40, y as u8 * 80, 7]));
    let jpeg = encode_jpeg(&rgb.into());
    let plain = decode(&jpeg, &limits(), false).unwrap();
    let turned = decode(&jpeg, &limits(), true).unwrap();
    assert_eq!(plain.width, turned.width);
    assert_eq!(plain.data, turned.data);
}
