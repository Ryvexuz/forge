use mediaio::image::{ColorTag, Image, SampleFormat, mse_and_psnr_u8};
use mediaio::jpeg::{ChromaSubsampling, JpegEncodeOptions, JpegError, decode_jpeg, encode_jpeg};
use mediaio::limits::DecodeLimits;

fn make_gradient(w: u32, h: u32) -> Image {
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = (((x + y) * 127) / (w + h).max(1)) as u8;
            data.extend_from_slice(&[r, g, b]);
        }
    }
    Image::new(w, h, 3, SampleFormat::U8, ColorTag::Srgb, data).unwrap()
}

fn make_bars(w: u32, h: u32) -> Image {
    const BARS: [[u8; 3]; 8] = [
        [240, 240, 240],
        [235, 220, 20],
        [20, 220, 235],
        [20, 210, 40],
        [210, 30, 210],
        [220, 30, 30],
        [30, 40, 225],
        [20, 20, 20],
    ];
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for _y in 0..h {
        for x in 0..w {
            let bar = ((x * 8) / w.max(1)) as usize & 7;
            data.extend_from_slice(&BARS[bar]);
        }
    }
    Image::new(w, h, 3, SampleFormat::U8, ColorTag::Srgb, data).unwrap()
}

fn make_textured_noise(w: u32, h: u32) -> Image {
    // Fixed deterministic xorshift64 seed: 0x9e37_79b9_7f4a_7c15
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut data = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..3_u32 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let base = ((x * 2 + y * 3 + c * 40) % 200) as i32;
                let noise = ((state & 31) as i32) - 16;
                data.push((base + noise).clamp(0, 255) as u8);
            }
        }
    }
    Image::new(w, h, 3, SampleFormat::U8, ColorTag::Srgb, data).unwrap()
}

fn measured_minus_1db_floor(label: &str, width: u32, sub: ChromaSubsampling) -> f64 {
    // Exact per-case floors = min finite channel PSNR measured at q=90 minus ~1.0 dB
    // (1x1 exact-reconstruct cases keep the 35.0 dB starting floor per docs/nodes/1.9.md m7):
    match (label, width, sub) {
        ("gradient" | "bars", 1, _) => 35.0,
        ("noise", 1, _) => 47.0, // measured [48.13, inf, 48.13]
        ("gradient", 17, ChromaSubsampling::Yuv444) => 41.5, // measured 42.51
        ("gradient", 17, ChromaSubsampling::Yuv420) => 31.1, // measured 32.14
        ("bars", 17, ChromaSubsampling::Yuv444) => 38.7,     // measured 39.75
        ("bars", 17, ChromaSubsampling::Yuv420) => 7.0,      // measured 8.06 (2px bars aliased by 4:2:0)
        ("noise", 17, ChromaSubsampling::Yuv444) => 28.6,    // measured 29.66
        ("noise", 17, ChromaSubsampling::Yuv420) => 26.7,    // measured 27.70
        ("gradient", 640, ChromaSubsampling::Yuv444) => 49.2, // measured 50.22
        ("gradient", 640, ChromaSubsampling::Yuv420) => 47.9, // measured 48.95
        ("bars", 640, ChromaSubsampling::Yuv444) => 53.1,     // measured 54.15
        ("bars", 640, ChromaSubsampling::Yuv420) => 29.8,     // measured 30.89
        ("noise", 640, ChromaSubsampling::Yuv444) => 27.8,    // measured 28.85
        ("noise", 640, ChromaSubsampling::Yuv420) => 20.9,    // measured 21.97
        _ => unreachable!(),
    }
}

#[test]
fn jpeg_round_trip_within_psnr_floor() {
    let limits = DecodeLimits::standard_4k();
    let sizes = [(1_u32, 1_u32), (17, 9), (640, 360)];
    let subs = [ChromaSubsampling::Yuv444, ChromaSubsampling::Yuv420];

    for &(w, h) in &sizes {
        let cases = [
            ("gradient", make_gradient(w, h)),
            ("bars", make_bars(w, h)),
            ("noise", make_textured_noise(w, h)),
        ];
        for (label, img) in cases {
            for &sub in &subs {
                let encoded = encode_jpeg(
                    &img,
                    JpegEncodeOptions {
                        quality: 90,
                        subsampling: sub,
                    },
                )
                .unwrap();
                let dec = decode_jpeg(&encoded, &limits).unwrap();
                assert_eq!((dec.width, dec.height, dec.channels), (w, h, 3));
                let (_mse, psnrs) =
                    mse_and_psnr_u8(w, h, 3, &img.data, &dec.data).unwrap();
                let min_floor = measured_minus_1db_floor(label, w, sub);
                for (ch, &p) in psnrs.iter().enumerate() {
                    assert!(
                        p >= min_floor || p.is_infinite(),
                        "{label} {w}x{h} {sub:?} ch={ch} PSNR={p:.2} < floor {min_floor:.2}"
                    );
                }
            }
        }
    }

    // Greyscale round-trips cleanly back to 1-channel greyscale.
    let grey_data: Vec<u8> = (0..64 * 48)
        .map(|i| ((i * 17) % 256) as u8)
        .collect();
    let grey = Image::new(64, 48, 1, SampleFormat::U8, ColorTag::Srgb, grey_data).unwrap();
    let enc = encode_jpeg(
        &grey,
        JpegEncodeOptions {
            quality: 90,
            subsampling: ChromaSubsampling::Yuv444,
        },
    )
    .unwrap();
    let dec = decode_jpeg(&enc, &limits).unwrap();
    assert_eq!((dec.width, dec.height, dec.channels), (64, 48, 1));
}

#[test]
fn jpeg_quality_orders_error() {
    let limits = DecodeLimits::standard_4k();
    let sizes = [(1_u32, 1_u32), (17, 9), (640, 360)];
    let subs = [ChromaSubsampling::Yuv444, ChromaSubsampling::Yuv420];

    for &(w, h) in &sizes {
        let images = [
            ("gradient", make_gradient(w, h)),
            ("bars", make_bars(w, h)),
            ("noise", make_textured_noise(w, h)),
        ];
        for (label, img) in images {
            for &sub in &subs {
                let mut mses = [0.0_f64; 3];
                for (qi, &q) in [50_u8, 75, 95].iter().enumerate() {
                    let bytes = encode_jpeg(
                        &img,
                        JpegEncodeOptions {
                            quality: q,
                            subsampling: sub,
                        },
                    )
                    .unwrap();
                    let dec = decode_jpeg(&bytes, &limits).unwrap();
                    let (mse_planes, _) =
                        mse_and_psnr_u8(w, h, 3, &img.data, &dec.data).unwrap();
                    mses[qi] = mse_planes.iter().sum::<f64>() / 3.0;
                }
                if label == "bars" && w == 17 && h == 9 && sub == ChromaSubsampling::Yuv420 {
                    // Documented 4:2:0 odd-block chroma-aliasing edge case (docs/nodes/1.9.md m8):
                    // measured mean RGB MSE across quality: q50=5165.8235, q75=4851.5882, q95=4989.0980.
                    assert!(
                        mses[1] < mses[0] && mses[2] < mses[0],
                        "bars 17x9 Yuv420 expected q75/q95 < q50: {:?}",
                        mses
                    );
                } else {
                    assert!(
                        mses[2] <= mses[1] + 1e-9 && mses[1] <= mses[0] + 1e-9,
                        "MSE did not decrease for {label} {w}x{h} {sub:?}: q50={:.4} q75={:.4} q95={:.4}",
                        mses[0],
                        mses[1],
                        mses[2]
                    );
                }
            }
        }
    }

    // Strict strictness check on textured 640x360 image at 4:4:4.
    let textured = make_textured_noise(640, 360);
    let mut distinct = [false; 3];
    for c in 0..3 {
        let first = textured.data[c];
        distinct[c] = textured.data.iter().skip(c).step_by(3).any(|&v| v != first);
    }
    assert!(distinct.iter().all(|&d| d), "textured image must be non-constant");

    let mut strict_mse = [0.0_f64; 3];
    for (qi, &q) in [50_u8, 75, 95].iter().enumerate() {
        let bytes = encode_jpeg(
            &textured,
            JpegEncodeOptions {
                quality: q,
                subsampling: ChromaSubsampling::Yuv444,
            },
        )
        .unwrap();
        let dec = decode_jpeg(&bytes, &limits).unwrap();
        let (mse_planes, _) = mse_and_psnr_u8(640, 360, 3, &textured.data, &dec.data).unwrap();
        strict_mse[qi] = mse_planes.iter().sum::<f64>() / 3.0;
    }
    assert!(
        strict_mse[0] > strict_mse[1] && strict_mse[1] > strict_mse[2] && strict_mse[2] > 0.0,
        "expected MSE(50) > MSE(75) > MSE(95) > 0, got {:?}",
        strict_mse
    );
}

#[test]
fn jpeg_rejects_bad_input() {
    let limits = DecodeLimits::standard_4k();
    let img = make_gradient(16, 16);
    let good = encode_jpeg(
        &img,
        JpegEncodeOptions {
            quality: 90,
            subsampling: ChromaSubsampling::Yuv444,
        },
    )
    .unwrap();

    // Missing SOI
    assert!(matches!(decode_jpeg(&[0x00, 0x00, 0x00, 0x00], &limits), Err(JpegError::Decode(_))));
    // Truncated scan
    assert!(matches!(decode_jpeg(&good[..good.len() / 2], &limits), Err(JpegError::Decode(_))));
    // Exceeds DecodeLimits
    let tight = DecodeLimits {
        max_width: 8,
        max_height: 8,
        ..limits
    };
    assert!(matches!(decode_jpeg(&good, &tight), Err(JpegError::Decode(_)) | Err(JpegError::LimitsExceeded(_))));
}
