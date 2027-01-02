//! Differential tests against the `image` crate. Every comparison asserts.

use image::GenericImageView;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use picture_ingress::{Format, Limits, Picture, decode, decode_format};

fn limits() -> Limits {
    Limits::standard()
}

fn image_decode(bytes: &[u8]) -> image::DynamicImage {
    image::load_from_memory(bytes).expect("image crate must decode the fixture")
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

fn encode_subsampled(sampling: SamplingFactor, restart: Option<u16>, progressive: bool) -> Vec<u8> {
    let w = 32_u16;
    let h = 24_u16;
    let mut rgb = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
    for y in 0..h {
        for x in 0..w {
            rgb.extend_from_slice(&[(x * 7) as u8, (y * 9) as u8, ((x * y) % 251) as u8]);
        }
    }
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 85);
    enc.set_sampling_factor(sampling);
    if let Some(interval) = restart {
        enc.set_restart_interval(interval);
    }
    enc.set_progressive(progressive);
    enc.encode(&rgb, w, h, ColorType::Rgb).unwrap();
    out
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
fn jpeg_420_422_restart_and_progressive_match() {
    for (name, bytes) in [
        (
            "444",
            encode_subsampled(SamplingFactor::R_4_4_4, None, false),
        ),
        (
            "420",
            encode_subsampled(SamplingFactor::R_4_2_0, None, false),
        ),
        (
            "422",
            encode_subsampled(SamplingFactor::R_4_2_2, None, false),
        ),
        (
            "restart",
            encode_subsampled(SamplingFactor::R_4_2_0, Some(4), false),
        ),
        (
            "progressive",
            encode_subsampled(SamplingFactor::R_4_4_4, None, true),
        ),
    ] {
        let theirs = image_decode(&bytes).to_rgba8();
        let (w, h, ours) = ours_rgba(&bytes);
        assert_eq!((w, h), theirs.dimensions(), "{name}");
        let raw = theirs.into_raw();
        let mut max = 0_u8;
        for (a, b) in ours.iter().zip(raw.iter()) {
            max = max.max(a.abs_diff(*b));
        }
        let tol = if name == "progressive" { 4 } else { 3 };
        assert!(
            max <= tol,
            "{name} JPEG max per-channel delta {max} > {tol}"
        );
    }
}

#[test]
fn jpeg_cmyk_matches_image_crate() {
    let w = 16_u16;
    let h = 8_u16;
    let mut cmyk = Vec::new();
    for i in 0..(w * h) {
        cmyk.extend_from_slice(&[(i * 3) as u8, (i * 5) as u8, (i * 7) as u8, (i * 11) as u8]);
    }
    let mut out = Vec::new();
    Encoder::new(&mut out, 90)
        .encode(&cmyk, w, h, ColorType::Cmyk)
        .unwrap();
    assert_jpeg(&out, 4);
}

#[test]
fn bmp_rgb_and_32bit_match() {
    let rgb = image::RgbImage::from_fn(13, 7, |x, y| {
        image::Rgb([(x * 17) as u8, (y * 31) as u8, 90])
    });
    assert_exact(&encode_bmp(&rgb.clone().into()));

    // 32-bit BI_RGB, including a non-zero fourth byte. The image crate keeps RGB.
    let mut bmp = encode_bmp(&rgb.into());
    // Rewrite as a hand-built 2x1 32-bit BMP so the fourth byte is present.
    let _ = bmp.pop();
    let mut raw = Vec::new();
    raw.extend_from_slice(b"BM");
    raw.extend_from_slice(&62_u32.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&54_u32.to_le_bytes());
    raw.extend_from_slice(&40_u32.to_le_bytes());
    raw.extend_from_slice(&2_i32.to_le_bytes());
    raw.extend_from_slice(&1_i32.to_le_bytes());
    raw.extend_from_slice(&1_u16.to_le_bytes());
    raw.extend_from_slice(&32_u16.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&16_u32.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&0_u32.to_le_bytes());
    raw.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 99]);
    assert_eq!(raw.len(), 62);
    assert_exact(&raw);
    let ours = decode(&raw, &limits(), false).unwrap();
    assert_eq!(ours.color, picture_ingress::Color::Rgb);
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
    let rgb = image::RgbImage::from_fn(4, 2, |x, y| image::Rgb([x as u8 * 40, y as u8 * 80, 7]));
    let jpeg = encode_jpeg(&rgb.into());
    let plain = decode(&jpeg, &limits(), false).unwrap();
    let turned = decode(&jpeg, &limits(), true).unwrap();
    assert_eq!(plain.width, turned.width);
    assert_eq!(plain.data, turned.data);
}

#[test]
fn bad_exif_does_not_reject_the_jpeg() {
    let rgb = image::RgbImage::from_pixel(4, 4, image::Rgb([9, 8, 7]));
    let mut jpeg = encode_jpeg(&rgb.into());
    // APP1 with a truncated EXIF payload, inserted after SOI.
    let app1 = [
        0xff, 0xe1, 0x00, 0x0a, b'E', b'x', b'i', b'f', 0, 0, b'I', b'I',
    ];
    jpeg.splice(2..2, app1);
    let theirs = image_decode(&jpeg);
    let ours = decode(&jpeg, &limits(), false).expect("bad EXIF must not reject the JPEG");
    assert_eq!((ours.width, ours.height), theirs.dimensions());
}
