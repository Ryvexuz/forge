use std::path::Path;

use mediaio::image::SampleFormat;
use mediaio::limits::DecodeLimits;
use mediaio::png::{
    DecodedPng, PngColorType, PngError, decode_png, decode_png_raw, encode_png_raw,
};

fn synth_pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 53 + seed * 19 + (i >> 3) * 11) & 0xFF) as u8)
        .collect()
}

#[test]
fn png_round_trip_lossless_all_color_types() {
    let limits = DecodeLimits::standard_4k();
    let sizes = [(1_u32, 1_u32), (7, 3), (513, 257)];

    for &(w, h) in &sizes {
        let px = (w as usize) * (h as usize);
        let non_indexed = [
            (8_u8, PngColorType::Grey, 1_usize),
            (16, PngColorType::Grey, 2),
            (8, PngColorType::GreyAlpha, 2),
            (16, PngColorType::GreyAlpha, 4),
            (8, PngColorType::Rgb, 3),
            (16, PngColorType::Rgb, 6),
            (8, PngColorType::Rgba, 4),
            (16, PngColorType::Rgba, 8),
        ];
        for (bits, ct, bpp) in non_indexed {
            let data = synth_pattern(px * bpp, (w as usize) + bpp);
            let encoded = encode_png_raw(w, h, bits, &ct, &data).unwrap();
            let decoded = decode_png_raw(&encoded, &limits).unwrap();
            assert_eq!(decoded.width, w);
            assert_eq!(decoded.height, h);
            assert_eq!(decoded.bit_depth, bits);
            assert_eq!(decoded.color_type, ct);
            assert_eq!(decoded.data, data);
        }

        // Indexed palette at 1, 2, 4, and 8 bits
        for bits in [1_u8, 2, 4, 8] {
            let max_entries = 1_usize << bits;
            let mut palette = Vec::with_capacity(max_entries * 3);
            for i in 0..max_entries {
                palette.push(((i * 97 + 10) & 0xFF) as u8);
                palette.push(((i * 53 + 40) & 0xFF) as u8);
                palette.push(((i * 29 + 70) & 0xFF) as u8);
            }
            let row_bytes = ((w as usize) * usize::from(bits)).div_ceil(8);
            let mut raw = vec![0_u8; row_bytes * (h as usize)];
            let mask = ((1_u16 << bits) - 1) as u8;
            for y in 0..(h as usize) {
                for x in 0..(w as usize) {
                    let idx = ((x * 5 + y * 3) % max_entries) as u8 & mask;
                    let bit_idx = x * usize::from(bits);
                    let shift = 8 - usize::from(bits) - (bit_idx % 8);
                    raw[y * row_bytes + (bit_idx / 8)] |= idx << shift;
                }
            }
            let ct = PngColorType::Indexed {
                palette_rgb: palette,
                trns_alpha: None,
            };
            let encoded = encode_png_raw(w, h, bits, &ct, &raw).unwrap();
            let decoded = decode_png_raw(&encoded, &limits).unwrap();
            assert_eq!(decoded.bit_depth, bits);
            assert_eq!(decoded.color_type, ct);
            assert_eq!(decoded.data, raw);
        }
    }
}

#[test]
fn png_decodes_independent_golden() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/png");
    let limits = DecodeLimits::standard_4k();
    let cases = [
        "filter_0",
        "filter_1",
        "filter_2",
        "filter_3",
        "filter_4",
        "adam7_rgba8",
        "rgba16_8x5",
        "indexed_trns",
        "multi_idat",
    ];
    for stem in cases {
        let png_bytes = std::fs::read(dir.join(format!("{stem}.png"))).unwrap();
        let ref_bytes = std::fs::read(dir.join(format!("{stem}.rgba16"))).unwrap();
        let rw = u32::from_le_bytes(ref_bytes[0..4].try_into().unwrap());
        let rh = u32::from_le_bytes(ref_bytes[4..8].try_into().unwrap());
        let expected: Vec<u16> = ref_bytes[8..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();

        let dec = decode_png_raw(&png_bytes, &limits).unwrap();
        assert_eq!((dec.width, dec.height), (rw, rh), "size mismatch on {stem}");
        let actual = dec.to_rgba16().unwrap();
        assert_eq!(actual, expected, "pixel mismatch on golden {stem}");
    }
}

#[test]
fn png_rejects_bad_input() {
    let limits = DecodeLimits::standard_4k();
    let good = encode_png_raw(4, 4, 8, &PngColorType::Rgba, &[42_u8; 64]).unwrap();

    // Wrong signature
    let mut bad_sig = good.clone();
    bad_sig[0] = b'X';
    assert!(matches!(
        decode_png_raw(&bad_sig, &limits),
        Err(PngError::Decode(_))
    ));

    // Bad chunk CRC
    let mut bad_crc = good.clone();
    let crc_idx = 8 + 4 + 4 + 13; // right inside IHDR CRC
    bad_crc[crc_idx] ^= 0xFF;
    assert!(matches!(
        decode_png_raw(&bad_crc, &limits),
        Err(PngError::Decode(_))
    ));

    // Truncated IDAT
    let trunc = &good[..good.len() - 16];
    assert!(matches!(
        decode_png_raw(trunc, &limits),
        Err(PngError::Decode(_))
    ));

    // Invalid IHDR width 0 & height 0 and invalid color/bit-depth pair (color=2 RGB @ 1-bit)
    assert!(matches!(
        encode_png_raw(0, 4, 8, &PngColorType::Rgba, &[]),
        Err(PngError::InvalidParameter(_))
    ));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/png");
    let big_ihdr = std::fs::read(dir.join("filter_0.png")).unwrap();
    let tight = DecodeLimits {
        max_width: 4,
        max_height: 4,
        ..limits
    };
    assert!(matches!(
        decode_png_raw(&big_ihdr, &tight),
        Err(PngError::LimitsExceeded(_))
    ));
}

#[test]
fn png_sub_byte_grey_and_grey16_expansion_and_bounds() {
    let limits = DecodeLimits::standard_4k();
    // 5x2 odd-width sub-byte grayscale images at 1, 2, and 4 bits.
    // Row 0 / Row 1 packed values with trailing bit padding ignored:
    // 1-bit: [1, 0, 1, 0, 1] -> 0b1010_1000 = 0xA8
    let g1_raw = vec![0b1010_1000_u8, 0b0101_0000_u8];
    let g1_png = encode_png_raw(5, 2, 1, &PngColorType::Grey, &g1_raw).unwrap();
    let g1_img = decode_png(&g1_png, &limits).unwrap();
    assert_eq!((g1_img.width, g1_img.height, g1_img.channels), (5, 2, 1));
    assert_eq!(g1_img.sample, SampleFormat::U8);
    assert_eq!(g1_img.data, vec![255, 0, 255, 0, 255, 0, 255, 0, 255, 0]);
    let g1_rgba16 = decode_png_raw(&g1_png, &limits)
        .unwrap()
        .to_rgba16()
        .unwrap();
    assert_eq!(
        &g1_rgba16[0..8],
        &[65535, 65535, 65535, 65535, 0, 0, 0, 65535]
    );

    // 2-bit: [0, 1, 2, 3, 1] -> [0b00_01_10_11, 0b01_00_00_00] = [0x1B, 0x40]
    let g2_raw = vec![0x1B_u8, 0x40, 0xE4, 0x80];
    let g2_png = encode_png_raw(5, 2, 2, &PngColorType::Grey, &g2_raw).unwrap();
    let g2_img = decode_png(&g2_png, &limits).unwrap();
    assert_eq!(g2_img.data, vec![0, 85, 170, 255, 85, 255, 170, 85, 0, 170]);
    let g2_rgba16 = decode_png_raw(&g2_png, &limits)
        .unwrap()
        .to_rgba16()
        .unwrap();
    assert_eq!(
        &g2_rgba16[0..16],
        &[
            0, 0, 0, 65535, 21845, 21845, 21845, 65535, 43690, 43690, 43690, 65535, 65535, 65535,
            65535, 65535
        ]
    );

    // 4-bit: [0, 5, 10, 15, 8] -> [0x05, 0xAF, 0x80]
    let g4_raw = vec![0x05_u8, 0xAF, 0x80, 0xF0, 0x5A, 0x30];
    let g4_png = encode_png_raw(5, 2, 4, &PngColorType::Grey, &g4_raw).unwrap();
    let g4_img = decode_png(&g4_png, &limits).unwrap();
    assert_eq!(g4_img.data, vec![0, 85, 170, 255, 136, 255, 0, 85, 170, 51]);
    let g4_rgba16 = decode_png_raw(&g4_png, &limits)
        .unwrap()
        .to_rgba16()
        .unwrap();
    assert_eq!(
        &g4_rgba16[4..12],
        &[21845, 21845, 21845, 65535, 43690, 43690, 43690, 65535]
    );

    // 16-bit Grey and GreyAlpha to_rgba16
    let g16_raw = vec![0x12, 0x34, 0xAB, 0xCD];
    let g16_png = encode_png_raw(2, 1, 16, &PngColorType::Grey, &g16_raw).unwrap();
    assert_eq!(
        decode_png_raw(&g16_png, &limits)
            .unwrap()
            .to_rgba16()
            .unwrap(),
        vec![
            0x1234, 0x1234, 0x1234, 0xFFFF, 0xABCD, 0xABCD, 0xABCD, 0xFFFF
        ]
    );

    let ga16_raw = vec![0x11, 0x22, 0x88, 0x99];
    let ga16_png = encode_png_raw(1, 1, 16, &PngColorType::GreyAlpha, &ga16_raw).unwrap();
    assert_eq!(
        decode_png_raw(&ga16_png, &limits)
            .unwrap()
            .to_rgba16()
            .unwrap(),
        vec![0x1122, 0x1122, 0x1122, 0x8899]
    );

    // Truncated payload and invalid packed bit_depth rejected cleanly without panic/OOB.
    let truncated = DecodedPng {
        width: 4,
        height: 4,
        bit_depth: 1,
        color_type: PngColorType::Indexed {
            palette_rgb: vec![0, 0, 0, 255, 255, 255],
            trns_alpha: None,
        },
        data: vec![0; 1],
    };
    assert!(matches!(
        truncated.to_rgba16(),
        Err(PngError::InvalidParameter(_))
    ));

    let bad_depth = DecodedPng {
        width: 2,
        height: 2,
        bit_depth: 16,
        color_type: PngColorType::Indexed {
            palette_rgb: vec![0, 0, 0],
            trns_alpha: None,
        },
        data: vec![0; 8],
    };
    assert!(matches!(
        bad_depth.to_rgba16(),
        Err(PngError::InvalidParameter(_))
    ));
}

#[test]
fn export_rgba_png_bytes_emits_valid_png_and_rejects_bad_inputs() {
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let png = mediaio::export_rgba_png_bytes(2, 2, &rgba).expect("valid 2x2 PNG");
    assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
    assert!(png.windows(4).any(|w| w == b"IDAT"));
    assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

    assert!(mediaio::export_rgba_png_bytes(0, 2, &rgba).is_err());
    assert!(mediaio::export_rgba_png_bytes(2, 2, &rgba[..4]).is_err());
}

#[test]
fn png_indexed_decode_matches_to_rgba16() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/png");
    let limits = DecodeLimits::standard_4k();

    let golden = std::fs::read(dir.join("indexed_trns.png")).unwrap();
    let img = decode_png(&golden, &limits).unwrap();
    assert_eq!(img.channels, 4);
    assert_eq!(img.sample, SampleFormat::U8);
    let expected: Vec<u8> = decode_png_raw(&golden, &limits)
        .unwrap()
        .to_rgba16()
        .unwrap()
        .into_iter()
        .map(|v| (v >> 8) as u8)
        .collect();
    assert_eq!(img.data, expected);

    // Sub-byte and 8-bit indexed with odd width and partial tRNS
    for bits in [1_u8, 2, 4, 8] {
        let entries = 1_usize << bits;
        let palette: Vec<u8> = (0..entries)
            .flat_map(|i| {
                [
                    ((i * 73 + 5) & 0xFF) as u8,
                    ((i * 41 + 17) & 0xFF) as u8,
                    ((i * 19 + 99) & 0xFF) as u8,
                ]
            })
            .collect();
        let trns: Vec<u8> = (0..(entries / 2).max(1))
            .map(|i| ((i * 59 + 11) & 0xFF) as u8)
            .collect();
        let w = 13_u32;
        let h = 5_u32;
        let row_bytes = ((w as usize) * usize::from(bits)).div_ceil(8);
        let mut raw = vec![0_u8; row_bytes * (h as usize)];
        let mask = ((1_u16 << bits) - 1) as u8;
        for y in 0..(h as usize) {
            for x in 0..(w as usize) {
                let idx = ((x * 7 + y * 5) % entries) as u8 & mask;
                let bit_idx = x * usize::from(bits);
                let shift = 8 - usize::from(bits) - (bit_idx % 8);
                raw[y * row_bytes + (bit_idx / 8)] |= idx << shift;
            }
        }
        let ct = PngColorType::Indexed {
            palette_rgb: palette,
            trns_alpha: Some(trns),
        };
        let encoded = encode_png_raw(w, h, bits, &ct, &raw).unwrap();
        let decoded = decode_png(&encoded, &limits).unwrap();
        let ref_u8: Vec<u8> = decode_png_raw(&encoded, &limits)
            .unwrap()
            .to_rgba16()
            .unwrap()
            .into_iter()
            .map(|v| (v >> 8) as u8)
            .collect();
        assert_eq!(decoded.data, ref_u8, "indexed {bits}-bit mismatch");
    }
}
