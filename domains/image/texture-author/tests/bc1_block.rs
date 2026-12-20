use texture_author::bc1_block::{
    Bc1Block, Bc1Error, Bc1Mode, MAX_IMAGE_DIM, Rgba8, decode_block, decode_image, encode_block,
    encode_image, rgb565_pack, rgb565_unpack,
};

fn max_rgb_channel_error(a: Rgba8, b: Rgba8) -> u8 {
    let dr = a.r.abs_diff(b.r);
    let dg = a.g.abs_diff(b.g);
    let db = a.b.abs_diff(b.b);
    dr.max(dg).max(db)
}

fn compute_rgb_psnr_db(orig: &[u8], recon: &[u8]) -> f64 {
    assert_eq!(orig.len(), recon.len());
    assert_eq!(orig.len() % 4, 0);
    let pixels = orig.len() / 4;
    let mut sse = 0u64;
    for i in 0..pixels {
        for c in 0..3 {
            let d = i64::from(orig[i * 4 + c]) - i64::from(recon[i * 4 + c]);
            sse += (d * d) as u64;
        }
    }
    if sse == 0 {
        return f64::INFINITY;
    }
    let mse = sse as f64 / (pixels as f64 * 3.0);
    10.0 * ((255.0_f64 * 255.0_f64) / mse).log10()
}

#[test]
fn rgb565_pack_unpack_known_values() {
    // Primary corners and black/white.
    assert_eq!(rgb565_pack(0, 0, 0), 0x0000);
    assert_eq!(rgb565_pack(255, 255, 255), 0xFFFF);
    assert_eq!(rgb565_pack(255, 0, 0), 0xF800);
    assert_eq!(rgb565_pack(0, 255, 0), 0x07E0);
    assert_eq!(rgb565_pack(0, 0, 255), 0x001F);

    assert_eq!(rgb565_unpack(0x0000), (0, 0, 0));
    assert_eq!(rgb565_unpack(0xFFFF), (255, 255, 255));
    assert_eq!(rgb565_unpack(0xF800), (255, 0, 0));
    assert_eq!(rgb565_unpack(0x07E0), (0, 255, 0));
    assert_eq!(rgb565_unpack(0x001F), (0, 0, 255));

    // Bit-replication mid-values:
    // r5 = 16 -> (16 << 3) | (16 >> 2) = 128 | 4 = 132
    // g6 = 32 -> (32 << 2) | (32 >> 4) = 128 | 2 = 130
    // b5 = 1  -> (1 << 3) | (1 >> 2)   = 8
    let packed = (16u16 << 11) | (32u16 << 5) | 1u16;
    assert_eq!(rgb565_unpack(packed), (132, 130, 8));
    assert_eq!(rgb565_pack(132, 130, 8), packed);
}

#[test]
fn rgb565_exhaustive_unpack_pack_roundtrip() {
    for value in 0u16..=u16::MAX {
        let (r, g, b) = rgb565_unpack(value);
        assert_eq!(
            rgb565_pack(r, g, b),
            value,
            "failed round-trip for 0x{value:04X} -> ({r}, {g}, {b})"
        );
    }
}

#[test]
fn rgb565_pack_rounding_bounds_and_monotonicity() {
    let mut prev_r = 0u16;
    let mut prev_g = 0u16;
    let mut prev_b = 0u16;
    for v in 0u8..=255 {
        let pr = rgb565_pack(v, 0, 0);
        let pg = rgb565_pack(0, v, 0);
        let pb = rgb565_pack(0, 0, v);

        assert!(pr >= prev_r, "red pack not monotonic at {v}");
        assert!(pg >= prev_g, "green pack not monotonic at {v}");
        assert!(pb >= prev_b, "blue pack not monotonic at {v}");
        prev_r = pr;
        prev_g = pg;
        prev_b = pb;

        let (ur, _, _) = rgb565_unpack(pr);
        let (_, ug, _) = rgb565_unpack(pg);
        let (_, _, ub) = rgb565_unpack(pb);
        assert!(ur.abs_diff(v) <= 4, "R error {} > 4 at {v}", ur.abs_diff(v));
        assert!(ug.abs_diff(v) <= 2, "G error {} > 2 at {v}", ug.abs_diff(v));
        assert!(ub.abs_diff(v) <= 4, "B error {} > 4 at {v}", ub.abs_diff(v));
    }
}

#[test]
fn decode_hand_crafted_4_color_block() {
    // c0 = 0xF800 -> (255, 0, 0)
    // c1 = 0x07E0 -> (0, 255, 0)
    // c0 > c1 => 4-color opaque palette:
    // p0 = (255, 0, 0, 255)
    // p1 = (0, 255, 0, 255)
    // p2 = ((2*255+0+1)/3, (2*0+255+1)/3, 0, 255) = (170, 85, 0, 255)
    // p3 = ((2*0+255+1)/3, (2*255+0+1)/3, 0, 255) = (85, 170, 0, 255)
    //
    // Row 0: [0, 1, 2, 3] -> byte 4 = 0b11_10_01_00 = 0xE4
    // Row 1: [3, 2, 1, 0] -> byte 5 = 0b00_01_10_11 = 0x1B
    // Row 2: [2, 2, 2, 2] -> byte 6 = 0b10_10_10_10 = 0xAA
    // Row 3: [3, 3, 1, 0] -> byte 7 = 0b00_01_11_11 = 0x1F
    let block = Bc1Block([0x00, 0xF8, 0xE0, 0x07, 0xE4, 0x1B, 0xAA, 0x1F]);
    let decoded = decode_block(&block);

    let p0 = Rgba8::new(255, 0, 0, 255);
    let p1 = Rgba8::new(0, 255, 0, 255);
    let p2 = Rgba8::new(170, 85, 0, 255);
    let p3 = Rgba8::new(85, 170, 0, 255);

    let expected = [
        p0, p1, p2, p3, // row 0
        p3, p2, p1, p0, // row 1
        p2, p2, p2, p2, // row 2
        p3, p3, p1, p0, // row 3
    ];
    assert_eq!(decoded, expected);

    // Also verify (2a + b + 1) / 3 rounding when (2a + b) % 3 == 2:
    // c0 = 0x001F -> (0, 0, 255), c1 = 0x0001 -> (0, 0, 8)
    // 2*255 + 8 + 1 = 519 => 519/3 = 173; 2*8 + 255 + 1 = 272 => 272/3 = 90
    let block2 = Bc1Block::from_parts(0x001F, 0x0001, 0x0000_00E4);
    let d2 = decode_block(&block2);
    assert_eq!(d2[0], Rgba8::rgb(0, 0, 255));
    assert_eq!(d2[1], Rgba8::rgb(0, 0, 8));
    assert_eq!(d2[2], Rgba8::rgb(0, 0, 173));
    assert_eq!(d2[3], Rgba8::rgb(0, 0, 90));
}

#[test]
fn decode_hand_crafted_3_color_plus_transparent_block() {
    // c0 = 0x07E0 -> (0, 255, 0)
    // c1 = 0xF800 -> (255, 0, 0)
    // c0 <= c1 => 3-color + transparent black:
    // p0 = (0, 255, 0, 255)
    // p1 = (255, 0, 0, 255)
    // p2 = ((0+255)/2, (255+0)/2, 0, 255) = (127, 127, 0, 255)
    // p3 = (0, 0, 0, 0)
    let block = Bc1Block([0xE0, 0x07, 0x00, 0xF8, 0xE4, 0xFF, 0x00, 0x55]);
    let decoded = decode_block(&block);

    let p0 = Rgba8::new(0, 255, 0, 255);
    let p1 = Rgba8::new(255, 0, 0, 255);
    let p2 = Rgba8::new(127, 127, 0, 255);
    let p3 = Rgba8::new(0, 0, 0, 0);

    let expected = [
        p0, p1, p2, p3, // 0xE4
        p3, p3, p3, p3, // 0xFF
        p0, p0, p0, p0, // 0x00
        p1, p1, p1, p1, // 0x55
    ];
    assert_eq!(decoded, expected);

    // Equal endpoints c0 == c1 also uses 3-color + transparent mode.
    let eq_block = Bc1Block::from_parts(0x1234, 0x1234, 0x0000_00E4);
    let (r, g, b) = rgb565_unpack(0x1234);
    let eq_decoded = decode_block(&eq_block);
    assert_eq!(eq_decoded[0], Rgba8::rgb(r, g, b));
    assert_eq!(eq_decoded[1], Rgba8::rgb(r, g, b));
    assert_eq!(eq_decoded[2], Rgba8::rgb(r, g, b));
    assert_eq!(eq_decoded[3], Rgba8::new(0, 0, 0, 0));
}

#[test]
fn encode_solid_color_exact_565_roundtrip() {
    let colors = [
        Rgba8::rgb(0, 0, 0),
        Rgba8::rgb(255, 255, 255),
        Rgba8::rgb(255, 0, 0),
        Rgba8::rgb(0, 255, 0),
        Rgba8::rgb(0, 0, 255),
        Rgba8::rgb(123, 45, 210),
        Rgba8::rgb(17, 200, 99),
    ];

    for color in colors {
        let block_in = [color; 16];
        let encoded = encode_block(&block_in, Bc1Mode::Opaque);
        let expected_c = rgb565_pack(color.r, color.g, color.b);
        let (er, eg, eb) = rgb565_unpack(expected_c);

        assert_eq!(encoded.c0(), expected_c);
        assert_eq!(encoded.c1(), expected_c);
        assert_eq!(encoded.indices(), 0);

        let decoded = decode_block(&encoded);
        for px in decoded {
            assert_eq!(px, Rgba8::rgb(er, eg, eb));
        }
    }
}

#[test]
fn encode_two_color_block_exactness() {
    let pairs = [
        // Pure diagonal pair (classic naive-AABB failure case).
        (Rgba8::rgb(255, 0, 0), Rgba8::rgb(0, 0, 255)),
        // High contrast black and white.
        (Rgba8::rgb(0, 0, 0), Rgba8::rgb(255, 255, 255)),
        // Non-565-aligned arbitrary colors.
        (Rgba8::rgb(37, 141, 219), Rgba8::rgb(211, 62, 44)),
        // Close colors.
        (Rgba8::rgb(100, 120, 140), Rgba8::rgb(140, 100, 180)),
    ];

    for (a, b) in pairs {
        // Test both balanced (8:8) and skewed (15:1) layouts.
        for pattern in [0u8, 1u8] {
            let mut pixels = [a; 16];
            if pattern == 0 {
                for (i, px) in pixels.iter_mut().enumerate() {
                    if (i + i / 4) % 2 == 1 {
                        *px = b;
                    }
                }
            } else {
                pixels[13] = b;
            }

            let encoded = encode_block(&pixels, Bc1Mode::Opaque);
            let decoded = decode_block(&encoded);

            for (orig, dec) in pixels.iter().zip(decoded.iter()) {
                assert_eq!(dec.a, 255);
                // R/B 565 quantization step is <= 9 (half-step <= 4); G step is <= 5 (half-step <= 2).
                assert!(
                    orig.r.abs_diff(dec.r) <= 8,
                    "R diff {} > 8 for {orig:?} vs {dec:?}",
                    orig.r.abs_diff(dec.r)
                );
                assert!(
                    orig.g.abs_diff(dec.g) <= 4,
                    "G diff {} > 4 for {orig:?} vs {dec:?}",
                    orig.g.abs_diff(dec.g)
                );
                assert!(
                    orig.b.abs_diff(dec.b) <= 8,
                    "B diff {} > 8 for {orig:?} vs {dec:?}",
                    orig.b.abs_diff(dec.b)
                );
            }
        }
    }

    // 565-aligned two-color block must round-trip with 0 error!
    let c_a = rgb565_unpack(0xF800);
    let c_b = rgb565_unpack(0x001F);
    let pa = Rgba8::rgb(c_a.0, c_a.1, c_a.2);
    let pb = Rgba8::rgb(c_b.0, c_b.1, c_b.2);
    let mut aligned = [pa; 16];
    for px in aligned.iter_mut().skip(8) {
        *px = pb;
    }
    let decoded = decode_block(&encode_block(&aligned, Bc1Mode::Opaque));
    assert_eq!(decoded, aligned);
}

#[test]
fn encode_gradient_error_bound() {
    // Linear monochrome gradient spanning 0..255 across 16 texels.
    let mut gray_grad = [Rgba8::default(); 16];
    for (i, px) in gray_grad.iter_mut().enumerate() {
        let v = (i * 17) as u8;
        *px = Rgba8::rgb(v, v, v);
    }
    let decoded_gray = decode_block(&encode_block(&gray_grad, Bc1Mode::Opaque));
    let max_gray_err = gray_grad
        .iter()
        .zip(decoded_gray.iter())
        .map(|(&a, &b)| max_rgb_channel_error(a, b))
        .max()
        .unwrap();
    // 4-level optimal quantizer over [0, 255] has theoretical minimum max error ~32.
    assert!(
        max_gray_err <= 45,
        "monochrome gradient max error {max_gray_err} exceeded bound"
    );

    // Smooth color gradient across a smaller local range (typical texture block).
    let mut local_grad = [Rgba8::default(); 16];
    for y in 0..4 {
        for x in 0..4 {
            let t = (y * 4 + x) as u8;
            local_grad[y * 4 + x] = Rgba8::rgb(80 + t * 4, 120 + t * 3, 200 - t * 4);
        }
    }
    let decoded_local = decode_block(&encode_block(&local_grad, Bc1Mode::Opaque));
    let max_local_err = local_grad
        .iter()
        .zip(decoded_local.iter())
        .map(|(&a, &b)| max_rgb_channel_error(a, b))
        .max()
        .unwrap();
    assert!(
        max_local_err <= 16,
        "local color gradient max error {max_local_err} exceeded bound"
    );
}

#[test]
fn opaque_mode_enforces_c0_gt_c1_invariant() {
    let cases = [
        // Ascending ramp (low to high).
        core::array::from_fn::<Rgba8, 16, _>(|i| Rgba8::new((i * 16) as u8, 40, 200, 0)),
        // Descending ramp (high to low).
        core::array::from_fn::<Rgba8, 16, _>(|i| Rgba8::new(((15 - i) * 16) as u8, 180, 30, 64)),
        // Pure green vs pure blue (c0 < c1 before swap).
        core::array::from_fn::<Rgba8, 16, _>(|i| {
            if i < 8 {
                Rgba8::new(0, 0, 255, 0)
            } else {
                Rgba8::new(0, 255, 0, 10)
            }
        }),
    ];

    for pixels in cases {
        let block = encode_block(&pixels, Bc1Mode::Opaque);
        assert!(
            block.c0() > block.c1(),
            "opaque mode violated c0 > c1: c0=0x{:04X}, c1=0x{:04X}",
            block.c0(),
            block.c1()
        );
        let decoded = decode_block(&block);
        assert!(decoded.iter().all(|p| p.a == 255));
    }
}

#[test]
fn opaque_mode_equal_endpoint_case() {
    // Two distinct 8-bit colors that round to the exact same RGB565 value.
    let c_a = Rgba8::rgb(100, 100, 100);
    let c_b = Rgba8::rgb(101, 100, 100);
    assert_eq!(
        rgb565_pack(c_a.r, c_a.g, c_a.b),
        rgb565_pack(c_b.r, c_b.g, c_b.b)
    );

    let mut pixels = [c_a; 16];
    for px in pixels.iter_mut().step_by(2) {
        *px = c_b;
    }

    let block = encode_block(&pixels, Bc1Mode::Opaque);
    assert_eq!(block.c0(), block.c1());
    assert_eq!(
        block.indices(),
        0,
        "equal-endpoint opaque block must emit all index 0"
    );

    let decoded = decode_block(&block);
    let (r, g, b) = rgb565_unpack(block.c0());
    for px in decoded {
        assert_eq!(px, Rgba8::rgb(r, g, b));
    }
}

#[test]
fn punch_through_alpha_threshold_and_c0_le_c1() {
    let mut pixels = [Rgba8::default(); 16];
    for (i, px) in pixels.iter_mut().enumerate() {
        *px = match i % 4 {
            0 => Rgba8::new(255, 0, 0, 0),     // transparent (< 128)
            1 => Rgba8::new(0, 255, 0, 127),   // transparent (< 128)
            2 => Rgba8::new(240, 40, 20, 128), // opaque (>= 128)
            _ => Rgba8::new(20, 40, 240, 255), // opaque (>= 128)
        };
    }

    let block = encode_block(&pixels, Bc1Mode::PunchThrough);
    assert!(
        block.c0() <= block.c1(),
        "punch-through mode must enforce c0 <= c1: c0=0x{:04X}, c1=0x{:04X}",
        block.c0(),
        block.c1()
    );

    let decoded = decode_block(&block);
    for i in 0..16 {
        let idx = (block.indices() >> (2 * i)) & 0b11;
        if pixels[i].a < 128 {
            assert_eq!(idx, 3, "transparent pixel {i} must map to index 3");
            assert_eq!(decoded[i], Rgba8::new(0, 0, 0, 0));
        } else {
            assert_ne!(idx, 3, "opaque pixel {i} must not map to index 3");
            assert_eq!(decoded[i].a, 255);
            assert!(max_rgb_channel_error(pixels[i], decoded[i]) <= 8);
        }
    }
}

#[test]
fn punch_through_all_transparent_block() {
    let pixels = core::array::from_fn::<Rgba8, 16, _>(|i| Rgba8::new(200, 100, 50, (i * 7) as u8));
    let block = encode_block(&pixels, Bc1Mode::PunchThrough);
    assert!(block.c0() <= block.c1());
    assert_eq!(block.indices(), 0xFFFF_FFFF);
    let decoded = decode_block(&block);
    assert!(decoded.iter().all(|&p| p == Rgba8::new(0, 0, 0, 0)));
}

#[test]
fn punch_through_opaque_black_not_transparent() {
    let mut pixels = [Rgba8::new(0, 0, 0, 255); 16];
    pixels[0] = Rgba8::new(255, 255, 255, 255);
    pixels[1] = Rgba8::new(128, 128, 128, 255);
    pixels[15] = Rgba8::new(200, 200, 200, 0); // transparent

    let block = encode_block(&pixels, Bc1Mode::PunchThrough);
    assert!(block.c0() <= block.c1());
    let decoded = decode_block(&block);
    for (i, &dec) in decoded.iter().enumerate() {
        if i == 15 {
            assert_eq!(dec, Rgba8::new(0, 0, 0, 0));
        } else {
            assert_eq!(dec.a, 255, "opaque pixel {i} became transparent");
        }
    }
}

#[test]
fn nearest_index_tie_breaks_to_lower_index() {
    // Solid active color with PunchThrough mode has palette [c, c, c, transparent]:
    // opaque pixels have distance 0 to indices 0, 1, and 2, so ties must pick index 0.
    let mut pixels = [Rgba8::new(255, 0, 0, 255); 16];
    pixels[15] = Rgba8::new(0, 0, 0, 0);
    let block = encode_block(&pixels, Bc1Mode::PunchThrough);
    for i in 0..15 {
        let idx = (block.indices() >> (2 * i)) & 0b11;
        assert_eq!(idx, 0, "tie for pixel {i} did not break to lower index 0");
    }
    assert_eq!((block.indices() >> 30) & 0b11, 3);

    // Construct a 2-endpoint block (0xFFFF white and 0x0000 black) with a pixel equidistant
    // between palette[2] = (170, 170, 170) and palette[3] = (85, 85, 85), wait: (127+128)/2
    // isn't integer; use 0xF800 (255,0,0) and 0x0000 (0,0,0) -> p0=255, p1=0, p2=170, p3=85.
    // Wait: (170 + 0)/2 = 85; instead p0=(248,0,0)=0xF800? No, 0xF800 is 255.
    // Use 0xF000 -> r5=30 -> (30<<3)|(30>>2) = 240+7 = 247, 0x0000 -> 0:
    // p0 = 247, p1 = 0, p2 = (494+1)/3 = 165, p3 = (247+1)/3 = 82.
    // Even better: 0x0000 (0) and 0x0800 -> r5=1 -> r=8: p0=8, p1=0, p2=(16+1)/3=5, p3=(8+1)/3=3.
    // Pixel r=4 is equidistant (dist 1) from p2=5 and p3=3 -> must choose index 2 over index 3!
    let mut tie_pixels = [Rgba8::rgb(8, 0, 0); 16];
    tie_pixels[0] = Rgba8::rgb(8, 0, 0);
    tie_pixels[1] = Rgba8::rgb(0, 0, 0);
    tie_pixels[2] = Rgba8::rgb(4, 0, 0); // equidistant from 5 (idx 2) and 3 (idx 3)
    for px in tie_pixels.iter_mut().skip(3).take(6) {
        *px = Rgba8::rgb(8, 0, 0);
    }
    for px in tie_pixels.iter_mut().skip(9) {
        *px = Rgba8::rgb(0, 0, 0);
    }
    let tie_block = encode_block(&tie_pixels, Bc1Mode::Opaque);
    assert_eq!(tie_block.c0(), rgb565_pack(8, 0, 0));
    assert_eq!(tie_block.c1(), rgb565_pack(0, 0, 0));
    let tie_idx = (tie_block.indices() >> 4) & 0b11;
    assert_eq!(
        tie_idx, 2,
        "pixel equidistant between index 2 (5) and index 3 (3) must pick lower index 2"
    );
}

#[test]
fn encode_image_5x3_padding_and_roundtrip() {
    // 5x3 image: blocks_x = 2, blocks_y = 1 => 16 bytes of BC1 data.
    // Left 4x3 block is pure red; right 1x3 strip (column x=4) is pure green.
    // Edge clamping means block (1, 0) receives 16 green pixels (no black padding bleed).
    let (w, h) = (5u32, 3u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            if x < 4 {
                rgba.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                rgba.extend_from_slice(&[0, 255, 0, 255]);
            }
        }
    }

    let bc1 = encode_image(w, h, &rgba, Bc1Mode::Opaque).expect("encode 5x3 failed");
    assert_eq!(
        bc1.len(),
        16,
        "5x3 image must encode to 2 blocks (16 bytes)"
    );

    // Second block (column 4 padded by clamping) must be pure solid green with 0 error.
    let block1 = Bc1Block(bc1[8..16].try_into().unwrap());
    assert_eq!(block1.c0(), rgb565_pack(0, 255, 0));
    assert_eq!(block1.c1(), rgb565_pack(0, 255, 0));
    assert_eq!(block1.indices(), 0);

    let decoded = decode_image(w, h, &bc1).expect("decode 5x3 failed");
    assert_eq!(decoded.len(), (w * h * 4) as usize);
    assert_eq!(decoded, rgba);
}

#[test]
fn encode_image_1x1_and_non_multiple_dimensions() {
    for (w, h) in [(1u32, 1u32), (3, 5), (7, 9), (4, 4), (8, 12)] {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    ((x * 37) % 256) as u8,
                    ((y * 53) % 256) as u8,
                    (((x + y) * 29) % 256) as u8,
                    255,
                ]);
            }
        }

        let expected_bc1 = w.div_ceil(4) as usize * h.div_ceil(4) as usize * 8;
        let bc1 = encode_image(w, h, &rgba, Bc1Mode::Opaque).unwrap();
        assert_eq!(bc1.len(), expected_bc1);

        let decoded = decode_image(w, h, &bc1).unwrap();
        assert_eq!(decoded.len(), rgba.len());

        if w == 1 && h == 1 {
            let c = rgb565_pack(rgba[0], rgba[1], rgba[2]);
            let (r, g, b) = rgb565_unpack(c);
            assert_eq!(decoded, vec![r, g, b, 255]);
        }
    }
}

#[test]
fn buffer_size_mismatch_errors() {
    // 4x4 expects 64 RGBA bytes and 8 BC1 bytes.
    assert_eq!(
        encode_image(4, 4, &[0u8; 63], Bc1Mode::Opaque),
        Err(Bc1Error::BufferSizeMismatch)
    );
    assert_eq!(
        encode_image(4, 4, &[0u8; 65], Bc1Mode::Opaque),
        Err(Bc1Error::BufferSizeMismatch)
    );
    assert_eq!(
        encode_image(5, 3, &[0u8; 56], Bc1Mode::PunchThrough),
        Err(Bc1Error::BufferSizeMismatch)
    );

    assert_eq!(
        decode_image(4, 4, &[0u8; 7]),
        Err(Bc1Error::BufferSizeMismatch)
    );
    assert_eq!(
        decode_image(4, 4, &[0u8; 9]),
        Err(Bc1Error::BufferSizeMismatch)
    );
    assert_eq!(
        decode_image(5, 3, &[0u8; 8]),
        Err(Bc1Error::BufferSizeMismatch)
    );
}

#[test]
fn zero_dimensions_errors() {
    for (w, h) in [(0u32, 0u32), (0, 4), (4, 0)] {
        assert_eq!(
            encode_image(w, h, &[], Bc1Mode::Opaque),
            Err(Bc1Error::ZeroSize)
        );
        assert_eq!(
            encode_image(w, h, &[], Bc1Mode::PunchThrough),
            Err(Bc1Error::ZeroSize)
        );
        assert_eq!(decode_image(w, h, &[]), Err(Bc1Error::ZeroSize));
    }
}

#[test]
fn bad_dimensions_overflow_and_bounds_errors() {
    for (w, h) in [
        (u32::MAX, u32::MAX),
        (u32::MAX, 1),
        (1, u32::MAX),
        (MAX_IMAGE_DIM + 1, 4),
        (4, MAX_IMAGE_DIM + 1),
    ] {
        assert_eq!(
            encode_image(w, h, &[], Bc1Mode::Opaque),
            Err(Bc1Error::BadDimensions)
        );
        assert_eq!(decode_image(w, h, &[]), Err(Bc1Error::BadDimensions));
    }
}

#[test]
fn encoding_determinism() {
    let mut block_pixels = [Rgba8::default(); 16];
    for (i, px) in block_pixels.iter_mut().enumerate() {
        let v = (i * 19 + 7) as u8;
        *px = Rgba8::new(v, v.wrapping_mul(3), 255u8.wrapping_sub(v), (i * 17) as u8);
    }

    let first_opaque = encode_block(&block_pixels, Bc1Mode::Opaque);
    let first_pt = encode_block(&block_pixels, Bc1Mode::PunchThrough);
    for _ in 0..8 {
        assert_eq!(encode_block(&block_pixels, Bc1Mode::Opaque), first_opaque);
        assert_eq!(encode_block(&block_pixels, Bc1Mode::PunchThrough), first_pt);
    }

    let (w, h) = (17u32, 13u32);
    let mut img = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            img.extend_from_slice(&[
                ((x * 13 + y * 7) % 256) as u8,
                ((x * 5 + y * 19) % 256) as u8,
                (((x * 23) ^ (y * 11)) % 256) as u8,
                if (x + y) % 5 == 0 { 64 } else { 255 },
            ]);
        }
    }

    let enc1 = encode_image(w, h, &img, Bc1Mode::Opaque).unwrap();
    let enc2 = encode_image(w, h, &img, Bc1Mode::Opaque).unwrap();
    assert_eq!(enc1, enc2);

    let pt1 = encode_image(w, h, &img, Bc1Mode::PunchThrough).unwrap();
    let pt2 = encode_image(w, h, &img, Bc1Mode::PunchThrough).unwrap();
    assert_eq!(pt1, pt2);
}

#[test]
fn synthetic_texture_roundtrip_psnr() {
    // Deterministic 64x64 synthetic PBR-like color texture with smooth gradients and panels.
    let (w, h) = (64u32, 64u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f64 / (w - 1) as f64;
            let fy = y as f64 / (h - 1) as f64;
            let wave = 0.5
                + 0.5 * ((fx * std::f64::consts::TAU).sin() * (fy * std::f64::consts::TAU).cos());
            let r = (30.0 + 190.0 * fx + 25.0 * wave).round().clamp(0.0, 255.0) as u8;
            let g = (25.0 + 170.0 * fy + 40.0 * (1.0 - wave))
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (40.0 + 160.0 * (1.0 - 0.5 * (fx + fy)) + 30.0 * wave)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let bc1 = encode_image(w, h, &rgba, Bc1Mode::Opaque).expect("encode synthetic texture");
    assert_eq!(bc1.len(), (w / 4 * h / 4 * 8) as usize);

    let decoded = decode_image(w, h, &bc1).expect("decode synthetic texture");
    assert_eq!(decoded.len(), rgba.len());

    let psnr = compute_rgb_psnr_db(&rgba, &decoded);
    assert!(
        psnr >= 35.0,
        "synthetic texture round-trip PSNR too low: {psnr:.2} dB (expected >= 35.0 dB)"
    );
}

#[test]
fn punch_through_image_roundtrip_alpha_mask() {
    let (w, h) = (13u32, 11u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let inside = (2..=10).contains(&x) && (2..=8).contains(&y);
            if inside {
                let t = (x + y) as u8;
                rgba.extend_from_slice(&[40 + t * 10, 60 + t * 8, 220 - t * 6, 255]);
            } else {
                rgba.extend_from_slice(&[99, 88, 77, 0]);
            }
        }
    }

    let bc1 = encode_image(w, h, &rgba, Bc1Mode::PunchThrough).unwrap();
    let decoded = decode_image(w, h, &bc1).unwrap();

    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            let inside = (2..=10).contains(&x) && (2..=8).contains(&y);
            if inside {
                assert_eq!(decoded[off + 3], 255, "opaque pixel ({x},{y}) lost alpha");
                for c in 0..3 {
                    assert!(
                        rgba[off + c].abs_diff(decoded[off + c]) <= 16,
                        "interior channel {c} error too large at ({x},{y})"
                    );
                }
            } else {
                assert_eq!(
                    &decoded[off..off + 4],
                    &[0, 0, 0, 0],
                    "transparent pixel ({x},{y}) must decode to transparent black"
                );
            }
        }
    }
}

#[test]
fn principal_axis_diagonal_colors() {
    // 4-stop anti-diagonal color ramp from bright green (0, 255, 0) to magenta (255, 0, 255).
    // A naive axis-aligned bounding box (0,0,0)..(255,255,255) would produce huge errors (~128);
    // orienting endpoints along the luminance-weighted principal axis recovers the exact diagonal.
    let stops = [
        Rgba8::rgb(0, 255, 0),
        Rgba8::rgb(85, 170, 85),
        Rgba8::rgb(170, 85, 170),
        Rgba8::rgb(255, 0, 255),
    ];
    let pixels = core::array::from_fn::<Rgba8, 16, _>(|i| stops[i % 4]);
    let decoded = decode_block(&encode_block(&pixels, Bc1Mode::Opaque));

    for (orig, dec) in pixels.iter().zip(decoded.iter()) {
        assert_eq!(
            orig, dec,
            "diagonal 4-stop ramp must decode bit-exact along principal axis"
        );
    }
}

#[test]
fn bc1_error_display_and_std_error() {
    let errors = [
        Bc1Error::BadDimensions,
        Bc1Error::BufferSizeMismatch,
        Bc1Error::ZeroSize,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let std_err: &dyn std::error::Error = &err;
        assert!(std_err.source().is_none());
    }
}
