use mediaio::exr::{
    ExrBounds, ExrChannel, ExrCompression, ExrError, ExrImage, ExrLayer, ExrLayout, ExrSamples,
    decode_exr, encode_exr,
};
use mediaio::limits::DecodeLimits;

#[test]
fn exr_round_trip_bit_exact_lossless() {
    let limits = DecodeLimits::standard_4k();
    let w = 17_u32;
    let h = 11_u32;
    let n = (w as usize) * (h as usize);

    // Special bit patterns: +0.0, -0.0, +inf, -inf, subnormal, max finite, NaN with custom payload.
    let f16_special: [u16; 7] = [
        0x0000, // +0.0
        0x8000, // -0.0
        0x7C00, // +inf
        0xFC00, // -inf
        0x0001, // smallest positive subnormal
        0x7BFF, // max finite f16
        0x7E2A, // quiet NaN with payload 0x22A
    ];
    let f32_special: [u32; 7] = [
        0x0000_0000, // +0.0
        0x8000_0000, // -0.0
        0x7F80_0000, // +inf
        0xFF80_0000, // -inf
        0x0000_0001, // smallest subnormal
        0x7F7F_FFFF, // max finite f32
        0x7FC0_1234, // quiet NaN with custom payload
    ];

    let mut ch_r = Vec::with_capacity(n);
    let mut ch_g = Vec::with_capacity(n);
    let mut ch_b = Vec::with_capacity(n);
    let mut ch_a = Vec::with_capacity(n);
    let mut ch_z = Vec::with_capacity(n);
    let mut ch_id = Vec::with_capacity(n);
    for i in 0..n {
        ch_r.push(f16_special[i % f16_special.len()]);
        ch_g.push(f16_special[(i + 2) % f16_special.len()]);
        ch_b.push(f16_special[(i + 4) % f16_special.len()]);
        ch_a.push(if i % 3 == 0 { 0x3C00 } else { f16_special[(i + 1) % f16_special.len()] });
        ch_z.push(f32_special[i % f32_special.len()]);
        ch_id.push(if i == 0 { u32::MAX } else { (i as u32).wrapping_mul(0x9E37_79B9) });
    }

    let lossless = [
        ExrCompression::None,
        ExrCompression::Rle,
        ExrCompression::Zip1,
        ExrCompression::Zip16,
        ExrCompression::Piz,
    ];
    let layouts = [ExrLayout::Scanlines, ExrLayout::Tiles(8, 8)];

    for &comp in &lossless {
        for &layout in &layouts {
            let src = ExrImage {
                display_window: ExrBounds {
                    min_x: -4,
                    min_y: -2,
                    width: 32,
                    height: 24,
                },
                layers: vec![
                    ExrLayer {
                        name: Some("beauty".into()),
                        data_position: (2, 3),
                        width: w,
                        height: h,
                        compression: comp,
                        layout,
                        channels: vec![
                            ExrChannel { name: "A".into(), samples: ExrSamples::F16Bits(ch_a.clone()) },
                            ExrChannel { name: "B".into(), samples: ExrSamples::F16Bits(ch_b.clone()) },
                            ExrChannel { name: "G".into(), samples: ExrSamples::F16Bits(ch_g.clone()) },
                            ExrChannel { name: "R".into(), samples: ExrSamples::F16Bits(ch_r.clone()) },
                        ],
                    },
                    ExrLayer {
                        name: Some("depth".into()),
                        data_position: (0, 0),
                        width: w,
                        height: h,
                        compression: comp,
                        layout,
                        channels: vec![
                            ExrChannel { name: "Z".into(), samples: ExrSamples::F32Bits(ch_z.clone()) },
                            ExrChannel { name: "id".into(), samples: ExrSamples::U32(ch_id.clone()) },
                        ],
                    },
                ],
            };
            let bytes = encode_exr(&src).expect("encode_exr");
            let dec = decode_exr(&bytes, &limits).expect("decode_exr");
            assert_eq!(dec, src, "bit-exact mismatch for {comp:?} {layout:?}");
        }
    }

    // Lossy EXR compressions must return named refusal instead of losing bits silently.
    for lossy in [ExrCompression::Pxr24, ExrCompression::B44, ExrCompression::Dwaa] {
        let img = ExrImage {
            display_window: ExrBounds { min_x: 0, min_y: 0, width: 4, height: 4 },
            layers: vec![ExrLayer {
                name: None,
                data_position: (0, 0),
                width: 4,
                height: 4,
                compression: lossy,
                layout: ExrLayout::Scanlines,
                channels: vec![ExrChannel { name: "R".into(), samples: ExrSamples::F32Bits(vec![0; 16]) }],
            }],
        };
        assert!(matches!(
            encode_exr(&img),
            Err(ExrError::UnsupportedLossyCompression(c)) if c == lossy
        ));
    }
}

#[test]
fn exr_rejects_bad_input() {
    let limits = DecodeLimits::standard_4k();
    let img = ExrImage {
        display_window: ExrBounds { min_x: 0, min_y: 0, width: 8, height: 8 },
        layers: vec![ExrLayer {
            name: None,
            data_position: (0, 0),
            width: 8,
            height: 8,
            compression: ExrCompression::None,
            layout: ExrLayout::Scanlines,
            channels: vec![ExrChannel { name: "Y".into(), samples: ExrSamples::F32Bits(vec![0; 64]) }],
        }],
    };
    let good = encode_exr(&img).unwrap();

    // Wrong magic number
    let mut bad_magic = good.clone();
    bad_magic[0] = 0;
    assert!(matches!(decode_exr(&bad_magic, &limits), Err(ExrError::Decode(_))));

    // Truncated chunk/offset table
    let trunc = &good[..good.len() / 2];
    assert!(matches!(decode_exr(trunc, &limits), Err(ExrError::Decode(_))));

    // DecodeLimits exceeded before pixel allocation
    let tight = DecodeLimits {
        max_width: 4,
        max_height: 4,
        ..limits
    };
    assert!(matches!(decode_exr(&good, &tight), Err(ExrError::LimitsExceeded(_))));
}
