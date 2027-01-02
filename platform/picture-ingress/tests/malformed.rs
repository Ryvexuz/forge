//! Malformed inputs must return errors and must not panic or hang.

use std::time::{Duration, Instant};

use picture_ingress::{Format, Limits, decode, decode_format};

fn limits() -> Limits {
    Limits {
        max_width: 1024,
        max_height: 1024,
        max_pixels: 200_000,
        max_bytes: 4 * 1024 * 1024,
    }
}

fn finishes(bytes: &[u8], format: Format) {
    let start = Instant::now();
    let _ = decode_format(bytes, format, &limits(), false);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "decode ran too long on malformed input"
    );
}

#[test]
fn truncated_bmp_returns_error() {
    let img = image::RgbImage::from_pixel(8, 6, image::Rgb([1, 2, 3]));
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Bmp,
        )
        .unwrap();
    for cut in [14, 20, 40, bytes.len() / 2, bytes.len() - 1] {
        let slice = &bytes[..cut.min(bytes.len())];
        assert!(decode(slice, &limits(), false).is_err(), "cut {cut}");
    }

    // BITMAPINFOHEADER claiming bitfields, with the mask bytes missing.
    let mut header = vec![0_u8; 54];
    header[0..2].copy_from_slice(b"BM");
    header[10..14].copy_from_slice(&54_u32.to_le_bytes());
    header[14..18].copy_from_slice(&40_u32.to_le_bytes());
    header[18..22].copy_from_slice(&2_i32.to_le_bytes());
    header[22..26].copy_from_slice(&2_i32.to_le_bytes());
    header[26..28].copy_from_slice(&1_u16.to_le_bytes());
    header[28..30].copy_from_slice(&16_u16.to_le_bytes());
    header[30..34].copy_from_slice(&3_u32.to_le_bytes());
    assert!(decode(&header, &limits(), false).is_err());
}

#[test]
fn jpeg_ff_fill_and_bad_progressive_do_not_hang() {
    let mut jpeg = vec![
        0xff, 0xd8, 0xff, 0xc2, 0x00, 0x0b, 8, 0, 8, 0, 8, 1, 1, 0x11, 0,
    ];
    jpeg.extend(std::iter::repeat(0xff).take(64));
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    finishes(&jpeg, Format::Jpeg);

    let mut bad_se = vec![0xff, 0xd8];
    // SOF2 8x8 one component, then SOS with Se = 200.
    bad_se.extend_from_slice(&[0xff, 0xc2, 0x00, 0x0b, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    bad_se.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 1, 1, 0x00, 1, 200, 0]);
    bad_se.extend_from_slice(&[0xff, 0xd9]);
    finishes(&bad_se, Format::Jpeg);
    assert!(decode_format(&bad_se, Format::Jpeg, &limits(), false).is_err());
}

#[test]
fn jpeg_limits_apply_before_large_allocation() {
    // SOF0 declares 60000x60000, which must fail the limit check.
    let mut jpeg = vec![
        0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 8, 0xea, 0x60, 0xea, 0x60, 1, 1, 0x11, 0,
    ];
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    let err = decode_format(&jpeg, Format::Jpeg, &Limits::standard(), false).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("too large") || text.contains("exceed"),
        "{text}"
    );
}

#[test]
fn progressive_refine_shift_is_rejected() {
    let mut jpeg = vec![
        0xff, 0xd8, 0xff, 0xc2, 0x00, 0x0b, 8, 0, 8, 0, 8, 1, 1, 0x11, 0,
    ];
    // SOS AC scan with Al = 15, which would shift past i16.
    jpeg.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 1, 1, 0x00, 1, 5, 0x0f]);
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    assert!(decode_format(&jpeg, Format::Jpeg, &limits(), false).is_err());
}
