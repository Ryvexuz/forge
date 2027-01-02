//! Fuzz target: JPEG decode must not panic.

use std::io::{self, Read};

fn main() {
    let mut data = Vec::new();
    io::stdin().read_to_end(&mut data).unwrap();
    let limits = picture_ingress::Limits {
        max_width: 4096,
        max_height: 4096,
        max_pixels: 1_000_000,
        max_bytes: 16 * 1024 * 1024,
    };
    let _ = picture_ingress::decode_format(&data, picture_ingress::Format::Jpeg, &limits, false);
}
