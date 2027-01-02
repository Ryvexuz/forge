//! Decode speed and memory versus the `image` crate.
//!
//!   cargo run -p picture-ingress --example decode_bench --release

use std::time::Instant;

use picture_ingress::{Limits, decode};

fn rss_kb() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn peak_kb() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn encode_png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
    });
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn encode_jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * 3 + y) % 256) as u8])
    });
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    bytes
}

fn encode_bmp(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Bmp,
        )
        .unwrap();
    bytes
}

fn bench(name: &str, bytes: &[u8], rounds: u32) {
    let limits = Limits::standard();
    let t0 = Instant::now();
    for _ in 0..rounds {
        let _ = decode(bytes, &limits, false).unwrap();
    }
    let ours = t0.elapsed();
    let t1 = Instant::now();
    for _ in 0..rounds {
        let _ = image::load_from_memory(bytes).unwrap();
    }
    let theirs = t1.elapsed();
    println!(
        "{name}: owned {:.3} ms/decode, image crate {:.3} ms/decode, ratio {:.2}x",
        ours.as_secs_f64() * 1000.0 / f64::from(rounds),
        theirs.as_secs_f64() * 1000.0 / f64::from(rounds),
        ours.as_secs_f64() / theirs.as_secs_f64()
    );
}

fn main() {
    let png = encode_png(512, 512);
    let jpeg = encode_jpeg(512, 512);
    let bmp = encode_bmp(512, 512);
    let before = rss_kb();
    bench("png 512", &png, 20);
    bench("jpeg 512", &jpeg, 20);
    bench("bmp 512", &bmp, 20);
    let after = rss_kb();
    println!(
        "memory: RSS {before} -> {after} KiB, peak HWM {} KiB",
        peak_kb()
    );
}
