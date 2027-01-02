//! Mutation loops that stand in for a libFuzzer run on stable Rust.

fn mutate_loop(format: picture_ingress::Format, bytes: &[u8]) {
    let limits = picture_ingress::Limits {
        max_width: 1024,
        max_height: 1024,
        max_pixels: 200_000,
        max_bytes: 4 * 1024 * 1024,
    };
    let _ = picture_ingress::decode_format(bytes, format, &limits, false);
    for i in (0..bytes.len()).step_by(3) {
        let mut m = bytes.to_vec();
        m[i] = m[i].wrapping_add(17);
        let _ = picture_ingress::decode_format(&m, format, &limits, false);
        if m.len() > 8 {
            m.truncate(m.len() / 2);
            let _ = picture_ingress::decode_format(&m, format, &limits, false);
        }
    }
}

#[test]
fn fuzz_png_mutations() {
    let img = image::RgbaImage::from_fn(9, 7, |x, y| image::Rgba([x as u8, y as u8, 3, 255]));
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    mutate_loop(picture_ingress::Format::Png, &bytes);
}

#[test]
fn fuzz_jpeg_mutations() {
    let img = image::RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8 * 8, y as u8 * 8, 40]));
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    mutate_loop(picture_ingress::Format::Jpeg, &bytes);
}

#[test]
fn fuzz_progressive_jpeg_mutations() {
    mutate_loop(
        picture_ingress::Format::Jpeg,
        include_bytes!("fixtures/progressive_420_37x23.jpg"),
    );
    mutate_loop(
        picture_ingress::Format::Jpeg,
        include_bytes!("fixtures/progressive_422_restart1_43x19.jpg"),
    );
}

#[test]
fn fuzz_bmp_mutations() {
    let img = image::RgbImage::from_fn(10, 6, |x, y| image::Rgb([x as u8 * 10, y as u8 * 10, 7]));
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Bmp,
        )
        .unwrap();
    mutate_loop(picture_ingress::Format::Bmp, &bytes);
}
