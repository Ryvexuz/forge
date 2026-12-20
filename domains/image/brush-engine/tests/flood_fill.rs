use brush_engine::flood_fill::{
    Connectivity, FillError, FillMask, FillOptions, SampleMode, apply_fill, fill_mask,
};

fn solid_rgba(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for _ in 0..(w as usize) * (h as usize) {
        buf.extend_from_slice(&color);
    }
    buf
}

fn set_px(pixels: &mut [u8], w: u32, x: u32, y: u32, color: [u8; 4]) {
    let base = ((y as usize) * (w as usize) + (x as usize)) * 4;
    pixels[base..base + 4].copy_from_slice(&color);
}

fn get_px(pixels: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let base = ((y as usize) * (w as usize) + (x as usize)) * 4;
    [
        pixels[base],
        pixels[base + 1],
        pixels[base + 2],
        pixels[base + 3],
    ]
}

fn assert_mask_invariants(mask: &FillMask, seed: (u32, u32)) {
    assert_eq!(mask.coverage.len(), (mask.w as usize) * (mask.h as usize));
    // Seed is always filled with coverage 255.
    assert_eq!(mask.coverage_at(seed.0, seed.1), Some(255));

    // count equals number of 255 coverage pixels.
    let full_count = mask.coverage.iter().filter(|&&c| c == 255).count();
    assert_eq!(mask.count, full_count);

    // bbox tightly bounds nonzero coverage.
    let mut expected: Option<(u32, u32, u32, u32)> = None;
    for y in 0..mask.h {
        for x in 0..mask.w {
            if mask.coverage_at(x, y).unwrap() > 0 {
                expected = Some(match expected {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    assert_eq!(mask.bbox, expected);
}

#[test]
fn uniform_image_fills_completely() {
    let w = 32;
    let h = 24;
    let pixels = solid_rgba(w, h, [120, 45, 200, 255]);
    let mask = fill_mask(&pixels, w, h, (13, 7), FillOptions::default()).unwrap();

    assert_mask_invariants(&mask, (13, 7));
    assert_eq!(mask.count, (w * h) as usize);
    assert_eq!(mask.bbox, Some((0, 0, w, h)));
    assert!(mask.coverage.iter().all(|&c| c == 255));
}

#[test]
fn tolerance_zero_matches_exact_only() {
    let w = 6;
    let h = 1;
    let base = [100, 110, 120, 200];
    let mut pixels = solid_rgba(w, h, base);
    // Exact match at x=1; 1-unit diffs on R, G, B, A at x=2..=5.
    set_px(&mut pixels, w, 2, 0, [101, 110, 120, 200]);
    set_px(&mut pixels, w, 3, 0, [100, 109, 120, 200]);
    set_px(&mut pixels, w, 4, 0, [100, 110, 121, 200]);
    set_px(&mut pixels, w, 5, 0, [100, 110, 120, 199]);

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 0,
            contiguous: false,
            ..Default::default()
        },
    )
    .unwrap();

    assert_mask_invariants(&mask, (0, 0));
    assert_eq!(mask.coverage, vec![255, 255, 0, 0, 0, 0]);
    assert_eq!(mask.count, 2);
    assert_eq!(mask.bbox, Some((0, 0, 2, 1)));
}

#[test]
fn tolerance_boundary_inclusive_exclusive() {
    let w = 9;
    let h = 1;
    let seed_color = [100, 100, 100, 100];
    let tol = 15u8;
    let mut pixels = solid_rgba(w, h, seed_color);

    // At diff == tol (included) on each channel (positive and negative).
    set_px(&mut pixels, w, 1, 0, [115, 100, 100, 100]);
    set_px(&mut pixels, w, 2, 0, [100, 85, 100, 100]);
    set_px(&mut pixels, w, 3, 0, [100, 100, 115, 100]);
    set_px(&mut pixels, w, 4, 0, [100, 100, 100, 85]);

    // At diff == tol + 1 (excluded) on each channel.
    set_px(&mut pixels, w, 5, 0, [116, 100, 100, 100]);
    set_px(&mut pixels, w, 6, 0, [100, 84, 100, 100]);
    set_px(&mut pixels, w, 7, 0, [100, 100, 116, 100]);
    set_px(&mut pixels, w, 8, 0, [100, 100, 100, 84]);

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: tol,
            contiguous: false,
            ..Default::default()
        },
    )
    .unwrap();

    assert_mask_invariants(&mask, (0, 0));
    assert_eq!(mask.coverage, vec![255, 255, 255, 255, 255, 0, 0, 0, 0]);
    assert_eq!(mask.count, 5);
}

#[test]
fn diagonal_wall_four_blocks_eight_leaks() {
    let w = 8;
    let h = 8;
    let bg = [10, 20, 30, 255];
    let wall = [240, 240, 240, 255];
    let mut pixels = solid_rgba(w, h, bg);

    // 1-pixel anti-diagonal wall separating upper-left and lower-right triangles.
    for i in 0..w {
        set_px(&mut pixels, w, w - 1 - i, i, wall);
    }

    let four = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            connectivity: Connectivity::Four,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&four, (0, 0));
    // Upper-left triangle has 7 + 6 + 5 + 4 + 3 + 2 + 1 = 28 pixels.
    assert_eq!(four.count, 28);
    assert_eq!(four.coverage_at(w - 1, h - 1), Some(0));
    assert_eq!(four.bbox, Some((0, 0, w - 1, h - 1)));

    let eight = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            connectivity: Connectivity::Eight,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&eight, (0, 0));
    // Leaks across diagonal wall: fills all 64 - 8 = 56 non-wall pixels.
    assert_eq!(eight.count, (w * h - w) as usize);
    assert_eq!(eight.coverage_at(w - 1, h - 1), Some(255));
    assert_eq!(eight.bbox, Some((0, 0, w, h)));
}

#[test]
fn spiral_maze_1024x1024_no_stack_overflow() {
    let n = 1024u32;
    let wall = [0, 0, 0, 255];
    let path = [255, 255, 255, 255];
    let mut pixels = solid_rgba(n, n, wall);

    // Carve an inward 1-pixel-wide spiral corridor separated by 1-pixel walls.
    let mut left: i32 = 0;
    let mut right: i32 = (n as i32) - 1;
    let mut top: i32 = 0;
    let mut bottom: i32 = (n as i32) - 1;
    let mut carved = 0usize;

    let mut carve = |x: i32, y: i32, pixels: &mut [u8]| {
        let ux = x as u32;
        let uy = y as u32;
        if get_px(pixels, n, ux, uy) != path {
            set_px(pixels, n, ux, uy, path);
            carved += 1;
        }
    };

    let mut last_px = (0u32, 0u32);
    loop {
        if left > right || top > bottom {
            break;
        }
        // Top edge left -> right
        for x in left..=right {
            carve(x, top, &mut pixels);
            last_px = (x as u32, top as u32);
        }
        // Right edge top -> bottom
        for y in (top + 1)..=bottom {
            carve(right, y, &mut pixels);
            last_px = (right as u32, y as u32);
        }
        if bottom - top < 2 {
            break;
        }
        // Bottom edge right -> left
        for x in (left..right).rev() {
            carve(x, bottom, &mut pixels);
            last_px = (x as u32, bottom as u32);
        }
        if right - left < 2 {
            break;
        }
        // Left edge bottom -> top + 2 (leaving a 1px wall below `top`)
        for y in ((top + 2)..bottom).rev() {
            carve(left, y, &mut pixels);
            last_px = (left as u32, y as u32);
        }
        // Connector step inward on row top + 2
        if left < right - 2 {
            carve(left + 1, top + 2, &mut pixels);
            last_px = ((left + 1) as u32, (top + 2) as u32);
        }
        left += 2;
        top += 2;
        right -= 2;
        bottom -= 2;
    }

    assert!(
        carved > 500_000,
        "spiral corridor should be deep, got {carved}"
    );

    // Seed at the innermost tip of the spiral and flood all the way out.
    let mask = fill_mask(&pixels, n, n, last_px, FillOptions::default()).unwrap();

    assert_mask_invariants(&mask, last_px);
    assert_eq!(mask.count, carved);
    assert_eq!(mask.coverage_at(0, 0), Some(255));
    assert_eq!(mask.coverage_at(1, 1), Some(0)); // Wall remains untouched.
    assert_eq!(mask.bbox, Some((0, 0, n, n)));
}

#[test]
fn non_contiguous_selects_disjoint_islands() {
    let w = 10;
    let h = 6;
    let barrier = [0, 0, 0, 255];
    let island = [50, 150, 250, 255];
    let mut pixels = solid_rgba(w, h, barrier);

    // Island 1: (1..=2, 1..=2) -> 4 pixels
    for y in 1..=2 {
        for x in 1..=2 {
            set_px(&mut pixels, w, x, y, island);
        }
    }
    // Island 2: (6..=8, 3..=4) -> 6 pixels
    for y in 3..=4 {
        for x in 6..=8 {
            set_px(&mut pixels, w, x, y, island);
        }
    }

    let contiguous = fill_mask(
        &pixels,
        w,
        h,
        (1, 1),
        FillOptions {
            contiguous: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&contiguous, (1, 1));
    assert_eq!(contiguous.count, 4);
    assert_eq!(contiguous.bbox, Some((1, 1, 3, 3)));
    assert_eq!(contiguous.coverage_at(7, 3), Some(0));

    let global = fill_mask(
        &pixels,
        w,
        h,
        (1, 1),
        FillOptions {
            contiguous: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&global, (1, 1));
    assert_eq!(global.count, 10);
    assert_eq!(global.bbox, Some((1, 1, 9, 5)));
    assert_eq!(global.coverage_at(7, 3), Some(255));
}

#[test]
fn mask_sample_mode_contiguous_and_non_contiguous() {
    let w = 6;
    let h = 4;
    // Heterogeneous RGBA layer where every pixel has a distinct color.
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for (i, chunk) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        chunk[0] = (i * 11) as u8;
        chunk[1] = (i * 37) as u8;
        chunk[2] = (i * 73) as u8;
        chunk[3] = 255;
    }

    // Single-channel mask with two islands around value 200 separated by 0s.
    #[rustfmt::skip]
    let sample_mask: Vec<u8> = vec![
        200, 205,   0,   0, 196, 200,
        202,   0,   0,   0,   0, 198,
          0,   0,  50,  50,   0,   0,
          0,   0,  50,  50,   0,   0,
    ];

    // Contiguous with tolerance 5 from (0, 0) (seed mask value = 200).
    let m_contig = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 5,
            sample: SampleMode::Mask(&sample_mask),
            contiguous: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&m_contig, (0, 0));
    assert_eq!(m_contig.count, 3); // (0,0)=200, (1,0)=205, (0,1)=202
    assert_eq!(m_contig.bbox, Some((0, 0, 2, 2)));
    assert_eq!(m_contig.coverage_at(4, 0), Some(0));

    // Non-contiguous with tolerance 5 from (0, 0): picks up both islands (196, 200, 198 too).
    let m_global = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 5,
            sample: SampleMode::Mask(&sample_mask),
            contiguous: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&m_global, (0, 0));
    assert_eq!(m_global.count, 6);
    assert_eq!(m_global.bbox, Some((0, 0, 6, 2)));
    assert_eq!(m_global.coverage_at(4, 0), Some(255));
    assert_eq!(m_global.coverage_at(5, 1), Some(255));
}

#[test]
fn seed_out_of_bounds_returns_error() {
    let w = 4;
    let h = 3;
    let pixels = solid_rgba(w, h, [0, 0, 0, 255]);

    for bad_seed in [(4, 0), (0, 3), (4, 3), (u32::MAX, 0), (0, u32::MAX)] {
        let err = fill_mask(&pixels, w, h, bad_seed, FillOptions::default()).unwrap_err();
        assert_eq!(err, FillError::SeedOutOfBounds);
    }
}

#[test]
fn size_mismatch_and_zero_size_errors() {
    // Zero size
    assert_eq!(
        fill_mask(&[], 0, 4, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::ZeroSize
    );
    assert_eq!(
        fill_mask(&[], 4, 0, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::ZeroSize
    );
    assert_eq!(
        fill_mask(&[], 0, 0, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::ZeroSize
    );

    // Pixel buffer size mismatch (short, long, overflow dimensions)
    let short = vec![0u8; 4 * 4 * 4 - 1];
    assert_eq!(
        fill_mask(&short, 4, 4, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::SizeMismatch
    );
    let long = vec![0u8; 4 * 4 * 4 + 4];
    assert_eq!(
        fill_mask(&long, 4, 4, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::SizeMismatch
    );
    assert_eq!(
        fill_mask(&[], u32::MAX, u32::MAX, (0, 0), FillOptions::default()).unwrap_err(),
        FillError::SizeMismatch
    );

    // SampleMode::Mask size mismatch
    let valid_pixels = solid_rgba(4, 4, [0, 0, 0, 255]);
    let bad_mask = vec![0u8; 15];
    assert_eq!(
        fill_mask(
            &valid_pixels,
            4,
            4,
            (0, 0),
            FillOptions {
                sample: SampleMode::Mask(&bad_mask),
                ..Default::default()
            }
        )
        .unwrap_err(),
        FillError::MaskSizeMismatch
    );
}

#[test]
fn one_by_one_image() {
    let pixels = solid_rgba(1, 1, [42, 84, 126, 200]);
    let sample_mask = [77u8];

    for connectivity in [Connectivity::Four, Connectivity::Eight] {
        for contiguous in [true, false] {
            for antialias_edge in [false, true] {
                for sample in [SampleMode::Layer, SampleMode::Mask(&sample_mask)] {
                    let mask = fill_mask(
                        &pixels,
                        1,
                        1,
                        (0, 0),
                        FillOptions {
                            tolerance: 10,
                            connectivity,
                            sample,
                            contiguous,
                            antialias_edge,
                        },
                    )
                    .unwrap();
                    assert_mask_invariants(&mask, (0, 0));
                    assert_eq!(mask.coverage, vec![255]);
                    assert_eq!(mask.bbox, Some((0, 0, 1, 1)));
                    assert_eq!(mask.count, 1);
                }
            }
        }
    }
}

#[test]
fn bbox_tightly_bounds_nonzero_coverage() {
    let w = 12;
    let h = 10;
    let mut pixels = solid_rgba(w, h, [0, 0, 0, 255]);

    // L-shaped region with pixels at (3,2)..(3,7) and (3,7)..(8,7).
    let fill_color = [100, 100, 100, 255];
    for y in 2..=7 {
        set_px(&mut pixels, w, 3, y, fill_color);
    }
    for x in 3..=8 {
        set_px(&mut pixels, w, x, 7, fill_color);
    }

    // Without AA: exact tight bbox is [3, 9) x [2, 8).
    let mask = fill_mask(&pixels, w, h, (3, 2), FillOptions::default()).unwrap();
    assert_mask_invariants(&mask, (3, 2));
    assert_eq!(mask.bbox, Some((3, 2, 9, 8)));
    assert_eq!(mask.count, 11);

    // Add a near-tolerance neighbor just outside the left edge at (2, 4) with diff=11 (tol=10).
    set_px(&mut pixels, w, 2, 4, [111, 100, 100, 255]);
    let mask_aa = fill_mask(
        &pixels,
        w,
        h,
        (3, 2),
        FillOptions {
            tolerance: 10,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask_aa, (3, 2));
    // Partial coverage at (2, 4) expands x0 from 3 to 2, while count stays 11.
    assert!(mask_aa.coverage_at(2, 4).unwrap() > 0);
    assert!(mask_aa.coverage_at(2, 4).unwrap() < 255);
    assert_eq!(mask_aa.bbox, Some((2, 2, 9, 8)));
    assert_eq!(mask_aa.count, 11);
}

#[test]
fn count_equals_255_coverage_pixels_with_antialias() {
    let w = 7;
    let h = 7;
    let tol = 10u8;
    // Background at diff = 15 (within AA falloff: 1 - 5/11 = 6/11 -> 139).
    let mut pixels = solid_rgba(w, h, [115, 100, 100, 255]);
    // 3x3 matched core at center (2..=4, 2..=4).
    for y in 2..=4 {
        for x in 2..=4 {
            set_px(&mut pixels, w, x, y, [100, 100, 100, 255]);
        }
    }

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (3, 3),
        FillOptions {
            tolerance: tol,
            connectivity: Connectivity::Four,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert_mask_invariants(&mask, (3, 3));
    assert_eq!(mask.count, 9);
    // 12 cardinal ring neighbors around the 3x3 core should have partial coverage 139.
    let partial_count = mask.coverage.iter().filter(|&&c| c > 0 && c < 255).count();
    assert_eq!(partial_count, 12);
    assert_eq!(mask.bbox, Some((1, 1, 6, 6)));
}

#[test]
fn antialias_edge_ring_golden_values() {
    // Verify exact formula: round(255 * (1 - (diff - tol) / (tol + 1))) clamped to 0..255.
    // With tol = 10 (denom = 11):
    //   diff = 11 -> 255 * 10 / 11 = 231.818... -> 232
    //   diff = 15 -> 255 *  6 / 11 = 139.090... -> 139
    //   diff = 20 -> 255 *  1 / 11 =  23.181... ->  23
    //   diff = 21 -> 255 *  0 / 11 =   0.0      ->   0
    //   diff = 50 -> clamped to 0
    let w = 5;
    let h = 5;
    let tol = 10u8;
    let mut pixels = solid_rgba(w, h, [200, 100, 100, 255]); // diff = 100 -> 0

    // Center seed at (2, 2)
    set_px(&mut pixels, w, 2, 2, [100, 100, 100, 255]);
    // 4 cardinal neighbors with different diffs
    set_px(&mut pixels, w, 2, 1, [111, 100, 100, 255]); // diff 11 -> 232
    set_px(&mut pixels, w, 3, 2, [115, 100, 100, 255]); // diff 15 -> 139
    set_px(&mut pixels, w, 2, 3, [120, 100, 100, 255]); // diff 20 -> 23
    set_px(&mut pixels, w, 1, 2, [121, 100, 100, 255]); // diff 21 -> 0
    // Diagonal neighbor with diff 11: excluded under Four, included under Eight.
    set_px(&mut pixels, w, 3, 1, [111, 100, 100, 255]);
    // Second-ring neighbor at (2, 0) with diff 11: must stay 0 (no cascading AA!).
    set_px(&mut pixels, w, 2, 0, [111, 100, 100, 255]);

    let mask_four = fill_mask(
        &pixels,
        w,
        h,
        (2, 2),
        FillOptions {
            tolerance: tol,
            connectivity: Connectivity::Four,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask_four, (2, 2));
    assert_eq!(mask_four.coverage_at(2, 2), Some(255));
    assert_eq!(mask_four.coverage_at(2, 1), Some(232));
    assert_eq!(mask_four.coverage_at(3, 2), Some(139));
    assert_eq!(mask_four.coverage_at(2, 3), Some(23));
    assert_eq!(mask_four.coverage_at(1, 2), Some(0));
    assert_eq!(mask_four.coverage_at(3, 1), Some(0)); // Diagonal ignored in 4-connectivity.
    assert_eq!(mask_four.coverage_at(2, 0), Some(0)); // Second ring never receives AA.
    assert_eq!(mask_four.count, 1);

    let mask_eight = fill_mask(
        &pixels,
        w,
        h,
        (2, 2),
        FillOptions {
            tolerance: tol,
            connectivity: Connectivity::Eight,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask_eight, (2, 2));
    assert_eq!(mask_eight.coverage_at(3, 1), Some(232)); // Diagonal included in 8-connectivity.
    assert_eq!(mask_eight.coverage_at(2, 0), Some(0)); // Still no second-ring cascade.

    // With tolerance == 0, AA formula produces 0 for every rejected pixel.
    let mask_tol0 = fill_mask(
        &pixels,
        w,
        h,
        (2, 2),
        FillOptions {
            tolerance: 0,
            connectivity: Connectivity::Eight,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask_tol0, (2, 2));
    assert_eq!(mask_tol0.count, 1);
    assert_eq!(mask_tol0.bbox, Some((2, 2, 3, 3)));
}

#[test]
fn apply_fill_blend_golden_values() {
    // 6-pixel row testing all key straight-alpha source-over cases.
    let w = 6;
    let h = 1;
    let mut pixels = vec![
        // px 0: opaque over opaque (cov = 255)
        10, 20, 30, 255, //
        // px 1: semi-transparent src over opaque dst (cov = 255)
        100, 0, 200, 255, //
        // px 2: semi-transparent src over semi-transparent dst (cov = 255)
        0, 0, 255, 128, //
        // px 3: semi-transparent src over transparent dst (cov = 255)
        99, 88, 77, 0, //
        // px 4: opaque src with partial coverage 128 over opaque dst
        0, 255, 0, 255, //
        // px 5: zero coverage (untouched)
        12, 34, 56, 78,
    ];

    // First test: opaque color [255, 0, 0, 255] on px 0 and px 4.
    let mask_opaque = FillMask {
        w,
        h,
        coverage: vec![255, 0, 0, 0, 128, 0],
        bbox: Some((0, 0, 5, 1)),
        count: 1,
    };
    apply_fill(&mut pixels, w, h, &mask_opaque, [255, 0, 0, 255]).unwrap();
    // px 0: exact overwrite -> [255, 0, 0, 255]
    assert_eq!(get_px(&pixels, w, 0, 0), [255, 0, 0, 255]);
    // px 4: cov=128 over [0, 255, 0, 255] -> R = round(255*128/255)=128, G = round(255*127/255)=127, A = 255
    assert_eq!(get_px(&pixels, w, 4, 0), [128, 127, 0, 255]);
    // px 5: untouched
    assert_eq!(get_px(&pixels, w, 5, 0), [12, 34, 56, 78]);

    // Second test: semi-transparent color [255, 0, 0, 128] on px 1, 2, 3.
    let mask_semi = FillMask {
        w,
        h,
        coverage: vec![0, 255, 255, 255, 0, 0],
        bbox: Some((1, 0, 4, 1)),
        count: 3,
    };
    apply_fill(&mut pixels, w, h, &mask_semi, [255, 0, 0, 128]).unwrap();
    // px 1: [255,0,0,128] over [100,0,200,255]:
    //   R = round((255*128 + 100*127)/255) = round(45340/255) = round(177.8039) = 178
    //   G = 0
    //   B = round((0*128 + 200*127)/255) = round(25400/255) = round(99.6078) = 100
    //   A = 255
    assert_eq!(get_px(&pixels, w, 1, 0), [178, 0, 100, 255]);
    // px 2: [255,0,0,128] over [0,0,255,128]:
    //   w_s = 128*255 = 32640, w_d = 128*127 = 16256, w_out = 48896
    //   A = round(48896/255) = round(191.749) = 192
    //   R = round(255*32640/48896) = round(170.2225) = 170
    //   G = 0
    //   B = round(255*16256/48896) = round(84.7774) = 85
    assert_eq!(get_px(&pixels, w, 2, 0), [170, 0, 85, 192]);
    // px 3: [255,0,0,128] over [99,88,77,0]:
    //   w_d = 0 -> RGB = src RGB, A = 128
    assert_eq!(get_px(&pixels, w, 3, 0), [255, 0, 0, 128]);
    // px 5: still untouched
    assert_eq!(get_px(&pixels, w, 5, 0), [12, 34, 56, 78]);
}

#[test]
fn apply_fill_alpha_zero_is_noop() {
    let w = 8;
    let h = 8;
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for i in 0..(w * h) {
        pixels.push((i * 3) as u8);
        pixels.push((i * 7) as u8);
        pixels.push((i * 13) as u8);
        pixels.push(((i % 5) * 60) as u8);
    }
    let original = pixels.clone();
    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 255,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(mask.count, (w * h) as usize);

    apply_fill(&mut pixels, w, h, &mask, [255, 128, 64, 0]).unwrap();
    assert_eq!(pixels, original);
}

#[test]
fn determinism_across_repeated_runs() {
    let w = 24;
    let h = 20;
    let mut base_pixels = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let v = (((x * 17 + y * 31) ^ (x * y)) % 64) as u8;
            set_px(&mut base_pixels, w, x, y, [100 + v, 120, 140, 200]);
        }
    }

    let opts = FillOptions {
        tolerance: 20,
        connectivity: Connectivity::Eight,
        sample: SampleMode::Layer,
        contiguous: true,
        antialias_edge: true,
    };

    let ref_mask = fill_mask(&base_pixels, w, h, (10, 10), opts).unwrap();
    let mut ref_out = base_pixels.clone();
    apply_fill(&mut ref_out, w, h, &ref_mask, [30, 220, 90, 180]).unwrap();

    for _ in 0..10 {
        let mask = fill_mask(&base_pixels, w, h, (10, 10), opts).unwrap();
        assert_eq!(mask, ref_mask);
        let mut out = base_pixels.clone();
        apply_fill(&mut out, w, h, &mask, [30, 220, 90, 180]).unwrap();
        assert_eq!(out, ref_out);
    }
}

#[test]
fn tolerance_max_255_fills_entire_image() {
    let w = 16;
    let h = 12;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for (i, b) in pixels.iter_mut().enumerate() {
        *b = (i.wrapping_mul(97)) as u8;
    }

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (5, 5),
        FillOptions {
            tolerance: 255,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask, (5, 5));
    assert_eq!(mask.count, (w * h) as usize);
    assert_eq!(mask.bbox, Some((0, 0, w, h)));
}

#[test]
fn alpha_channel_participates_in_tolerance_and_aa() {
    let w = 4;
    let h = 1;
    let mut pixels = solid_rgba(w, h, [50, 50, 50, 200]);
    set_px(&mut pixels, w, 1, 0, [50, 50, 50, 190]); // alpha diff 10 (== tol)
    set_px(&mut pixels, w, 2, 0, [50, 50, 50, 189]); // alpha diff 11 (tol + 1 -> AA 232)
    set_px(&mut pixels, w, 3, 0, [50, 50, 50, 0]); // alpha diff 200 -> 0

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 10,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask, (0, 0));
    assert_eq!(mask.coverage, vec![255, 255, 232, 0]);
    assert_eq!(mask.count, 2);
    assert_eq!(mask.bbox, Some((0, 0, 3, 1)));
}

#[test]
fn single_row_and_single_column_images() {
    // 1xN vertical strip
    let mut col = solid_rgba(1, 7, [20, 20, 20, 255]);
    set_px(&mut col, 1, 0, 3, [250, 250, 250, 255]);
    let m_col = fill_mask(&col, 1, 7, (0, 1), FillOptions::default()).unwrap();
    assert_mask_invariants(&m_col, (0, 1));
    assert_eq!(m_col.coverage, vec![255, 255, 255, 0, 0, 0, 0]);
    assert_eq!(m_col.bbox, Some((0, 0, 1, 3)));

    // Nx1 horizontal strip
    let mut row = solid_rgba(7, 1, [20, 20, 20, 255]);
    set_px(&mut row, 7, 4, 0, [250, 250, 250, 255]);
    let m_row = fill_mask(&row, 7, 1, (6, 0), FillOptions::default()).unwrap();
    assert_mask_invariants(&m_row, (6, 0));
    assert_eq!(m_row.coverage, vec![0, 0, 0, 0, 0, 255, 255]);
    assert_eq!(m_row.bbox, Some((5, 0, 7, 1)));
}

#[test]
fn checkerboard_four_vs_eight_connectivity() {
    let w = 10;
    let h = 10;
    let mut pixels = solid_rgba(w, h, [0, 0, 0, 255]);
    for y in 0..h {
        for x in 0..w {
            if (x + y) % 2 == 0 {
                set_px(&mut pixels, w, x, y, [255, 255, 255, 255]);
            }
        }
    }

    let four = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            connectivity: Connectivity::Four,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&four, (0, 0));
    assert_eq!(four.count, 1);
    assert_eq!(four.bbox, Some((0, 0, 1, 1)));

    let eight = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            connectivity: Connectivity::Eight,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&eight, (0, 0));
    assert_eq!(eight.count, 50);
    assert_eq!(eight.bbox, Some((0, 0, w, h)));
}

#[test]
fn seed_always_filled_when_isolated() {
    let w = 5;
    let h = 5;
    let mut pixels = solid_rgba(w, h, [200, 200, 200, 255]);
    set_px(&mut pixels, w, 2, 2, [10, 20, 30, 255]);

    let mask = fill_mask(&pixels, w, h, (2, 2), FillOptions::default()).unwrap();
    assert_mask_invariants(&mask, (2, 2));
    assert_eq!(mask.count, 1);
    assert_eq!(mask.bbox, Some((2, 2, 3, 3)));
}

#[test]
fn antialias_edge_in_non_contiguous_mode() {
    let w = 7;
    let h = 1;
    let mut pixels = solid_rgba(w, h, [200, 100, 100, 255]);
    // Two disjoint matching pixels at x=0 and x=6, each next to an AA-eligible pixel (diff=11, tol=10).
    set_px(&mut pixels, w, 0, 0, [100, 100, 100, 255]);
    set_px(&mut pixels, w, 1, 0, [111, 100, 100, 255]);
    set_px(&mut pixels, w, 5, 0, [111, 100, 100, 255]);
    set_px(&mut pixels, w, 6, 0, [100, 100, 100, 255]);
    // Middle pixel at x=3 has diff=11 too, but is NOT adjacent to any filled pixel -> stays 0!
    set_px(&mut pixels, w, 3, 0, [111, 100, 100, 255]);

    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 10,
            contiguous: false,
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask, (0, 0));
    assert_eq!(mask.coverage, vec![255, 232, 0, 0, 0, 232, 255]);
    assert_eq!(mask.count, 2);
}

#[test]
fn antialias_edge_with_mask_sample_mode() {
    let w = 5;
    let h = 1;
    let pixels = solid_rgba(w, h, [0, 0, 0, 255]);
    let sample_mask = [100u8, 105, 111, 115, 250];
    // tol = 10: x=0 (diff 0) -> 255, x=1 (diff 5) -> 255, x=2 (diff 11, adjacent to x=1) -> 232,
    // x=3 (diff 15, NOT adjacent to a 255 pixel) -> 0, x=4 -> 0.
    let mask = fill_mask(
        &pixels,
        w,
        h,
        (0, 0),
        FillOptions {
            tolerance: 10,
            sample: SampleMode::Mask(&sample_mask),
            antialias_edge: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_mask_invariants(&mask, (0, 0));
    assert_eq!(mask.coverage, vec![255, 255, 232, 0, 0]);
    assert_eq!(mask.count, 2);
    assert_eq!(mask.bbox, Some((0, 0, 3, 1)));
}

#[test]
fn apply_fill_validation_errors_and_empty_mask() {
    let mut pixels = solid_rgba(4, 4, [10, 20, 30, 255]);
    let original = pixels.clone();

    // Empty mask (bbox = None) is a no-op.
    let empty_mask = FillMask {
        w: 4,
        h: 4,
        coverage: vec![0; 16],
        bbox: None,
        count: 0,
    };
    apply_fill(&mut pixels, 4, 4, &empty_mask, [255, 0, 0, 255]).unwrap();
    assert_eq!(pixels, original);

    // Zero size
    assert_eq!(
        apply_fill(&mut [], 0, 4, &empty_mask, [255, 0, 0, 255]).unwrap_err(),
        FillError::ZeroSize
    );

    // Pixel buffer size mismatch
    let mut short = vec![0u8; 10];
    assert_eq!(
        apply_fill(&mut short, 4, 4, &empty_mask, [255, 0, 0, 255]).unwrap_err(),
        FillError::SizeMismatch
    );

    // Mask dimension mismatch
    let wrong_dims = FillMask {
        w: 2,
        h: 8,
        coverage: vec![0; 16],
        bbox: None,
        count: 0,
    };
    assert_eq!(
        apply_fill(&mut pixels, 4, 4, &wrong_dims, [255, 0, 0, 255]).unwrap_err(),
        FillError::MaskSizeMismatch
    );

    // Mask coverage length mismatch
    let wrong_len = FillMask {
        w: 4,
        h: 4,
        coverage: vec![0; 15],
        bbox: None,
        count: 0,
    };
    assert_eq!(
        apply_fill(&mut pixels, 4, 4, &wrong_len, [255, 0, 0, 255]).unwrap_err(),
        FillError::MaskSizeMismatch
    );

    // Out-of-bounds bbox in manually constructed FillMask
    let bad_bbox = FillMask {
        w: 4,
        h: 4,
        coverage: vec![255; 16],
        bbox: Some((0, 0, 5, 4)),
        count: 16,
    };
    assert_eq!(
        apply_fill(&mut pixels, 4, 4, &bad_bbox, [255, 0, 0, 255]).unwrap_err(),
        FillError::MaskSizeMismatch
    );
    assert_eq!(pixels, original);
}

#[test]
fn apply_fill_partial_coverage_with_semi_transparent_color() {
    // Verify exact non-double-rounded integer Porter-Duff when both color alpha and coverage are partial.
    let w = 2;
    let h = 1;
    let mut pixels = vec![
        // px 0: opaque white dst [255, 255, 255, 255]
        255, 255, 255, 255, //
        // px 1: transparent dst [0, 0, 0, 0]
        0, 0, 0, 0,
    ];
    let mask = FillMask {
        w,
        h,
        coverage: vec![128, 128],
        bbox: Some((0, 0, 2, 1)),
        count: 0,
    };
    // Source: [0, 0, 0, 128] with cov = 128 -> s_alpha = 16384/65025 ≈ 0.2519646
    apply_fill(&mut pixels, w, h, &mask, [0, 0, 0, 128]).unwrap();
    // px 0: each channel = round(255 * (65025 - 16384) / 65025) = round(190.749) = 191, A = 255
    assert_eq!(get_px(&pixels, w, 0, 0), [191, 191, 191, 255]);
    // px 1: RGB = [0, 0, 0], A = round(16384 / 255) = round(64.25098) = 64
    assert_eq!(get_px(&pixels, w, 1, 0), [0, 0, 0, 64]);
}
