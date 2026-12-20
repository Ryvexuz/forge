use std::collections::{BTreeMap, BTreeSet};

use texture_author::atlas_pack::{
    AtlasOptions, AtlasPage, MAX_ATLAS_DIM, PackError, PackRect, Placed, Skyline, occupancy, pack,
    uv_rect,
};

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        self.0
    }

    fn range(&mut self, lo: u32, hi_inclusive: u32) -> u32 {
        let span = u64::from(hi_inclusive - lo) + 1;
        lo + (self.next_u64() % span) as u32
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

fn assert_invariants(rects: &[PackRect], pages: &[AtlasPage], opts: &AtlasOptions) {
    let inputs: BTreeMap<u32, PackRect> = rects.iter().map(|r| (r.id, *r)).collect();
    let mut seen = BTreeSet::new();
    let pad = opts.padding;

    for page in pages {
        assert!(page.width > 0 && page.height > 0);
        if opts.power_of_two {
            assert!(
                page.width.is_power_of_two(),
                "page width {} is not POT",
                page.width
            );
            assert!(
                page.height.is_power_of_two(),
                "page height {} is not POT",
                page.height
            );
        } else {
            assert!(page.width <= opts.max_width);
            assert!(page.height <= opts.max_height);
        }
        assert!(!page.placed.is_empty());

        for p in &page.placed {
            let src = inputs
                .get(&p.id)
                .expect("placed id must exist in input set");
            assert!(seen.insert(p.id), "duplicate placed id {}", p.id);

            if p.rotated {
                assert!(opts.allow_rotate, "rotated when allow_rotate is false");
                assert_eq!((p.w, p.h), (src.h, src.w), "rotated rect must swap w/h");
            } else {
                assert_eq!((p.w, p.h), (src.w, src.h), "unrotated rect must keep w/h");
            }

            assert!(p.x >= pad, "left padding violated for id {}", p.id);
            assert!(p.y >= pad, "top padding violated for id {}", p.id);
            assert!(
                u64::from(p.x) + u64::from(p.w) + u64::from(pad) <= u64::from(page.width),
                "right bound violated for id {}",
                p.id
            );
            assert!(
                u64::from(p.y) + u64::from(p.h) + u64::from(pad) <= u64::from(page.height),
                "bottom bound violated for id {}",
                p.id
            );
        }

        // Brute-force pairwise non-overlap check including padding halos.
        for (i, a) in page.placed.iter().enumerate() {
            let ax0 = a.x - pad;
            let ay0 = a.y - pad;
            let ax1 = a.x + a.w + pad;
            let ay1 = a.y + a.h + pad;
            for b in &page.placed[i + 1..] {
                let bx0 = b.x - pad;
                let by0 = b.y - pad;
                let bx1 = b.x + b.w + pad;
                let by1 = b.y + b.h + pad;
                let disjoint = ax1 <= bx0 || bx1 <= ax0 || ay1 <= by0 || by1 <= ay0;
                assert!(
                    disjoint,
                    "padded overlap between id {} ({ax0},{ay0})..({ax1},{ay1}) and id {} ({bx0},{by0})..({bx1},{by1})",
                    a.id, b.id
                );
            }
        }

        let occ = occupancy(page);
        let expected_area: u128 = page
            .placed
            .iter()
            .map(|p| u128::from(p.w) * u128::from(p.h))
            .sum();
        let expected_occ =
            expected_area as f64 / (u128::from(page.width) * u128::from(page.height)) as f64;
        assert!((occ - expected_occ).abs() < 1e-12);
        assert!((0.0..=1.0).contains(&occ));
    }

    assert_eq!(
        seen.len(),
        rects.len(),
        "every input id must be placed once"
    );
}

#[test]
fn empty_input_returns_empty_vec() {
    let opts = AtlasOptions::default();
    let pages = pack(&[], &opts).expect("empty input should succeed");
    assert!(pages.is_empty());
}

#[test]
fn single_rect_no_padding() {
    let rects = [PackRect {
        id: 7,
        w: 37,
        h: 19,
    }];
    let opts = AtlasOptions {
        max_width: 256,
        max_height: 256,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].width, 37);
    assert_eq!(pages[0].height, 19);
    assert_eq!(
        pages[0].placed,
        vec![Placed {
            id: 7,
            x: 0,
            y: 0,
            w: 37,
            h: 19,
            rotated: false,
        }]
    );
    assert!((occupancy(&pages[0]) - 1.0).abs() < 1e-12);
}

#[test]
fn single_rect_with_padding() {
    let rects = [PackRect {
        id: 1,
        w: 10,
        h: 20,
    }];
    let opts = AtlasOptions {
        max_width: 128,
        max_height: 128,
        padding: 3,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].width, 16);
    assert_eq!(pages[0].height, 26);
    assert_eq!(
        pages[0].placed[0],
        Placed {
            id: 1,
            x: 3,
            y: 3,
            w: 10,
            h: 20,
            rotated: false,
        }
    );
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn perfect_four_square_tile() {
    let rects: Vec<PackRect> = (0..4).map(|id| PackRect { id, w: 32, h: 32 }).collect();
    for heuristic in [Skyline::BottomLeft, Skyline::MinWaste] {
        let opts = AtlasOptions {
            max_width: 64,
            max_height: 64,
            heuristic,
            ..AtlasOptions::default()
        };
        let pages = pack(&rects, &opts).unwrap();
        assert_eq!(pages.len(), 1);
        assert_eq!((pages[0].width, pages[0].height), (64, 64));
        assert!((occupancy(&pages[0]) - 1.0).abs() < 1e-12);
        assert_invariants(&rects, &pages, &opts);
    }
}

#[test]
fn sort_order_max_side_then_area_then_id() {
    let rects = [
        PackRect {
            id: 5,
            w: 20,
            h: 20,
        }, // max 20, area 400
        PackRect { id: 2, w: 30, h: 5 }, // max 30, area 150
        PackRect {
            id: 1,
            w: 20,
            h: 20,
        }, // max 20, area 400 (id < 5)
        PackRect {
            id: 3,
            w: 25,
            h: 10,
        }, // max 25, area 250
        PackRect {
            id: 4,
            w: 30,
            h: 10,
        }, // max 30, area 300 (area > 150)
    ];
    let opts = AtlasOptions {
        max_width: 128,
        max_height: 128,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    let order: Vec<u32> = pages[0].placed.iter().map(|p| p.id).collect();
    assert_eq!(order, vec![4, 2, 3, 1, 5]);
}

#[test]
fn brute_force_200_random_rects_bottom_left() {
    let mut rng = Lcg::new(0x5EED_CAFE_1234_5678);
    let rects: Vec<PackRect> = (0..200)
        .map(|id| PackRect {
            id,
            w: rng.range(4, 48),
            h: rng.range(4, 48),
        })
        .collect();
    let opts = AtlasOptions {
        max_width: 256,
        max_height: 256,
        padding: 1,
        allow_rotate: false,
        power_of_two: false,
        heuristic: Skyline::BottomLeft,
    };
    let pages = pack(&rects, &opts).unwrap();
    assert!(!pages.is_empty());
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn brute_force_200_random_rects_min_waste() {
    let mut rng = Lcg::new(0xDEAD_BEEF_9876_5432);
    let rects: Vec<PackRect> = (0..200)
        .map(|id| PackRect {
            id,
            w: rng.range(3, 52),
            h: rng.range(3, 52),
        })
        .collect();
    let opts = AtlasOptions {
        max_width: 256,
        max_height: 256,
        padding: 2,
        allow_rotate: true,
        power_of_two: true,
        heuristic: Skyline::MinWaste,
    };
    let pages = pack(&rects, &opts).unwrap();
    assert!(!pages.is_empty());
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn rotation_helps_fit_single_rect() {
    let rects = [PackRect {
        id: 42,
        w: 10,
        h: 100,
    }];
    let no_rot = AtlasOptions {
        max_width: 120,
        max_height: 40,
        allow_rotate: false,
        ..AtlasOptions::default()
    };
    assert_eq!(pack(&rects, &no_rot), Err(PackError::TooLarge(42)));

    let with_rot = AtlasOptions {
        allow_rotate: true,
        ..no_rot
    };
    let pages = pack(&rects, &with_rot).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].width, 100);
    assert_eq!(pages[0].height, 10);
    assert_eq!(
        pages[0].placed[0],
        Placed {
            id: 42,
            x: 0,
            y: 0,
            w: 100,
            h: 10,
            rotated: true,
        }
    );
    assert_invariants(&rects, &pages, &with_rot);
}

#[test]
fn rotation_reduces_page_height_or_count() {
    // 4 bars of 10x60 inside 64x45 fit cleanly in 1 page when rotated (40x60? no, 60x40).
    let rects: Vec<PackRect> = (0..4).map(|id| PackRect { id, w: 10, h: 60 }).collect();
    let opts = AtlasOptions {
        max_width: 64,
        max_height: 45,
        allow_rotate: true,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert!(pages[0].placed.iter().all(|p| p.rotated));
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn square_rect_never_rotated() {
    let rects = [PackRect {
        id: 1,
        w: 32,
        h: 32,
    }];
    let opts = AtlasOptions {
        max_width: 64,
        max_height: 64,
        allow_rotate: true,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert!(!pages[0].placed[0].rotated);
}

#[test]
fn multi_page_overflow() {
    let rects: Vec<PackRect> = (0..10).map(|id| PackRect { id, w: 40, h: 40 }).collect();
    let opts = AtlasOptions {
        max_width: 100,
        max_height: 100,
        ..AtlasOptions::default()
    };
    // Each 100x100 page fits at most 2x2 = 4 squares, so 10 squares need 3 pages.
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0].placed.len(), 4);
    assert_eq!(pages[1].placed.len(), 4);
    assert_eq!(pages[2].placed.len(), 2);
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn multi_page_backfills_earlier_pages() {
    let rects = [
        PackRect {
            id: 0,
            w: 60,
            h: 60,
        },
        PackRect {
            id: 1,
            w: 50,
            h: 50,
        }, // overflows page 0 (64x64)
        PackRect { id: 2, w: 4, h: 4 }, // fits in remaining corner of page 0
    ];
    let opts = AtlasOptions {
        max_width: 64,
        max_height: 64,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 2);
    let page0_ids: BTreeSet<u32> = pages[0].placed.iter().map(|p| p.id).collect();
    assert!(page0_ids.contains(&0));
    assert!(page0_ids.contains(&2));
    assert_eq!(pages[1].placed[0].id, 1);
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn padding_enforces_gaps_and_margins() {
    let rects: Vec<PackRect> = (0..16).map(|id| PackRect { id, w: 12, h: 10 }).collect();
    let opts = AtlasOptions {
        max_width: 128,
        max_height: 128,
        padding: 4,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert_invariants(&rects, &pages, &opts);

    // Explicitly verify content gap >= 2 * padding between every pair.
    let p = &pages[0].placed;
    for (i, a) in p.iter().enumerate() {
        for b in &p[i + 1..] {
            let dx =
                a.x.saturating_sub(b.x + b.w)
                    .max(b.x.saturating_sub(a.x + a.w));
            let dy =
                a.y.saturating_sub(b.y + b.h)
                    .max(b.y.saturating_sub(a.y + a.h));
            assert!(
                dx.max(dy) >= 8,
                "gap smaller than 2*padding between {} and {}",
                a.id,
                b.id
            );
        }
    }
}

#[test]
fn power_of_two_rounding() {
    let rects = [
        PackRect {
            id: 0,
            w: 33,
            h: 17,
        },
        PackRect {
            id: 1,
            w: 12,
            h: 10,
        },
    ];
    let opts = AtlasOptions {
        max_width: 128,
        max_height: 128,
        power_of_two: true,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert!(pages[0].width.is_power_of_two());
    assert!(pages[0].height.is_power_of_two());
    assert_eq!(pages[0].width, 64);
    assert_eq!(pages[0].height, 32);
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn power_of_two_exact_dimension_unchanged() {
    let rects = [PackRect {
        id: 0,
        w: 64,
        h: 32,
    }];
    let opts = AtlasOptions {
        max_width: 256,
        max_height: 256,
        power_of_two: true,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!((pages[0].width, pages[0].height), (64, 32));
}

#[test]
fn power_of_two_with_non_pot_max_dims() {
    let rects = [PackRect {
        id: 0,
        w: 70,
        h: 50,
    }];
    let opts = AtlasOptions {
        max_width: 100,
        max_height: 100,
        power_of_two: true,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!((pages[0].width, pages[0].height), (128, 64));
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn final_page_trimmed_tightly() {
    let rects = [
        PackRect {
            id: 0,
            w: 40,
            h: 40,
        },
        PackRect {
            id: 1,
            w: 40,
            h: 40,
        },
        PackRect { id: 2, w: 13, h: 7 },
    ];
    let opts = AtlasOptions {
        max_width: 60,
        max_height: 60,
        padding: 2,
        power_of_two: false,
        ..AtlasOptions::default()
    };
    let pages = pack(&rects, &opts).unwrap();
    let last = pages.last().unwrap();
    let max_x = last
        .placed
        .iter()
        .map(|p| p.x + p.w + opts.padding)
        .max()
        .unwrap();
    let max_y = last
        .placed
        .iter()
        .map(|p| p.y + p.h + opts.padding)
        .max()
        .unwrap();
    assert_eq!(last.width, max_x);
    assert_eq!(last.height, max_y);
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn uv_rect_without_inset() {
    let page = AtlasPage {
        width: 128,
        height: 64,
        placed: vec![],
    };
    let placed = Placed {
        id: 1,
        x: 32,
        y: 16,
        w: 64,
        h: 32,
        rotated: false,
    };
    let uv = uv_rect(&placed, &page, false);
    assert_eq!(uv, [0.25, 0.25, 0.75, 0.75]);
}

#[test]
fn uv_rect_with_half_texel_inset() {
    let page = AtlasPage {
        width: 100,
        height: 50,
        placed: vec![],
    };
    let placed = Placed {
        id: 1,
        x: 10,
        y: 4,
        w: 20,
        h: 10,
        rotated: false,
    };
    let uv = uv_rect(&placed, &page, true);
    let expected = [10.5 / 100.0, 4.5 / 50.0, 29.5 / 100.0, 13.5 / 50.0];
    for (a, b) in uv.iter().zip(expected.iter()) {
        assert!((a - b).abs() < 1e-6);
    }

    // 1x1 texel rect collapses both U and V to the exact texel center.
    let single = Placed {
        id: 2,
        x: 5,
        y: 7,
        w: 1,
        h: 1,
        rotated: false,
    };
    let uv1 = uv_rect(&single, &page, true);
    assert!((uv1[0] - 5.5 / 100.0).abs() < 1e-6);
    assert!((uv1[2] - 5.5 / 100.0).abs() < 1e-6);
    assert!((uv1[1] - 7.5 / 50.0).abs() < 1e-6);
    assert!((uv1[3] - 7.5 / 50.0).abs() < 1e-6);

    // Zero-size page never panics or yields NaN/Inf.
    let empty_page = AtlasPage {
        width: 0,
        height: 0,
        placed: vec![],
    };
    assert_eq!(uv_rect(&placed, &empty_page, true), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(uv_rect(&placed, &empty_page, false), [0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn rejects_zero_size_rects() {
    let opts = AtlasOptions::default();
    assert_eq!(
        pack(&[PackRect { id: 10, w: 0, h: 8 }], &opts),
        Err(PackError::ZeroSize(10))
    );
    assert_eq!(
        pack(&[PackRect { id: 11, w: 8, h: 0 }], &opts),
        Err(PackError::ZeroSize(11))
    );
    assert_eq!(
        pack(&[PackRect { id: 12, w: 0, h: 0 }], &opts),
        Err(PackError::ZeroSize(12))
    );
}

#[test]
fn rejects_duplicate_ids() {
    let opts = AtlasOptions::default();
    let rects = [
        PackRect { id: 3, w: 8, h: 8 },
        PackRect { id: 9, w: 12, h: 6 },
        PackRect { id: 3, w: 4, h: 4 },
    ];
    assert_eq!(pack(&rects, &opts), Err(PackError::DuplicateId(3)));
}

#[test]
fn rejects_too_large_rect_including_padding_and_rotation() {
    let opts = AtlasOptions {
        max_width: 64,
        max_height: 32,
        allow_rotate: true,
        padding: 0,
        ..AtlasOptions::default()
    };
    assert_eq!(
        pack(
            &[PackRect {
                id: 7,
                w: 65,
                h: 10
            }],
            &opts
        ),
        Err(PackError::TooLarge(7))
    );
    assert_eq!(
        pack(
            &[PackRect {
                id: 8,
                w: 33,
                h: 33
            }],
            &opts
        ),
        Err(PackError::TooLarge(8))
    );

    let padded = AtlasOptions {
        max_width: 64,
        max_height: 64,
        padding: 5,
        allow_rotate: true,
        ..AtlasOptions::default()
    };
    // 55 + 2*5 = 65 > 64.
    assert_eq!(
        pack(
            &[PackRect {
                id: 9,
                w: 55,
                h: 10
            }],
            &padded
        ),
        Err(PackError::TooLarge(9))
    );

    // Extreme padding must fail closed without overflow.
    let huge_pad = AtlasOptions {
        max_width: 64,
        max_height: 64,
        padding: u32::MAX,
        ..AtlasOptions::default()
    };
    assert_eq!(
        pack(&[PackRect { id: 10, w: 1, h: 1 }], &huge_pad),
        Err(PackError::TooLarge(10))
    );
}

#[test]
fn rejects_invalid_max_dimensions() {
    let rects = [PackRect { id: 1, w: 4, h: 4 }];
    for (w, h) in [
        (0, 64),
        (64, 0),
        (0, 0),
        (MAX_ATLAS_DIM + 1, 64),
        (64, MAX_ATLAS_DIM + 1),
    ] {
        let opts = AtlasOptions {
            max_width: w,
            max_height: h,
            ..AtlasOptions::default()
        };
        assert_eq!(
            pack(&rects, &opts),
            Err(PackError::InvalidMaxDimensions {
                width: w,
                height: h
            })
        );
        // Also fails closed on empty input.
        assert_eq!(
            pack(&[], &opts),
            Err(PackError::InvalidMaxDimensions {
                width: w,
                height: h
            })
        );
    }
}

#[test]
fn accepts_max_atlas_dim_boundary() {
    let opts = AtlasOptions {
        max_width: MAX_ATLAS_DIM,
        max_height: MAX_ATLAS_DIM,
        padding: 1,
        ..AtlasOptions::default()
    };
    let rects = [PackRect {
        id: 1,
        w: MAX_ATLAS_DIM - 2,
        h: 16,
    }];
    let pages = pack(&rects, &opts).unwrap();
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].width, MAX_ATLAS_DIM);
    assert_eq!(pages[0].height, 18);
    assert_invariants(&rects, &pages, &opts);
}

#[test]
fn determinism_across_repeated_runs_and_permutations() {
    let mut rng = Lcg::new(0xABCD_EF01_2345_6789);
    let base: Vec<PackRect> = (0..80)
        .map(|id| PackRect {
            id,
            w: rng.range(5, 35),
            h: rng.range(5, 35),
        })
        .collect();
    let mut permuted = base.clone();
    rng.shuffle(&mut permuted);

    for heuristic in [Skyline::BottomLeft, Skyline::MinWaste] {
        let opts = AtlasOptions {
            max_width: 128,
            max_height: 128,
            padding: 1,
            allow_rotate: true,
            power_of_two: false,
            heuristic,
        };
        let run1 = pack(&base, &opts).unwrap();
        let run2 = pack(&base, &opts).unwrap();
        let run_perm = pack(&permuted, &opts).unwrap();
        assert_eq!(run1, run2);
        assert_eq!(run1, run_perm);
    }
}

#[test]
fn occupancy_edge_cases() {
    assert_eq!(
        occupancy(&AtlasPage {
            width: 0,
            height: 64,
            placed: vec![],
        }),
        0.0
    );
    assert_eq!(
        occupancy(&AtlasPage {
            width: 64,
            height: 64,
            placed: vec![],
        }),
        0.0
    );
    let page = AtlasPage {
        width: 100,
        height: 100,
        placed: vec![
            Placed {
                id: 1,
                x: 0,
                y: 0,
                w: 50,
                h: 50,
                rotated: false,
            },
            Placed {
                id: 2,
                x: 50,
                y: 0,
                w: 25,
                h: 100,
                rotated: false,
            },
        ],
    };
    assert!((occupancy(&page) - 0.5).abs() < 1e-12);
}
