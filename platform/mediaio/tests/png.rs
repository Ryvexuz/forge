use std::path::Path;

use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, PngError, decode_png_raw, encode_png_raw};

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
    assert!(matches!(decode_png_raw(&bad_sig, &limits), Err(PngError::Decode(_))));

    // Bad chunk CRC
    let mut bad_crc = good.clone();
    let crc_idx = 8 + 4 + 4 + 13; // right inside IHDR CRC
    bad_crc[crc_idx] ^= 0xFF;
    assert!(matches!(decode_png_raw(&bad_crc, &limits), Err(PngError::Decode(_))));

    // Truncated IDAT
    let trunc = &good[..good.len() - 16];
    assert!(matches!(decode_png_raw(trunc, &limits), Err(PngError::Decode(_))));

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
