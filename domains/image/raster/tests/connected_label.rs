use std::collections::VecDeque;

use raster::connected_label::{Connectivity, LabelError, Labels, Region, label, label_u8};

/// Deterministic LCG for reproducible seeded random mask generation.
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }

    fn next_range(&mut self, upper: usize) -> usize {
        (self.next_u32() as usize) % upper
    }

    fn next_bool(&mut self, prob_percent: u32) -> bool {
        (self.next_u32() % 100) < prob_percent
    }
}

/// Parses an ASCII art grid (`#` or `1` = foreground, `.` or `0` = background)
/// into `(mask, width, height)`.
fn parse_mask(rows: &[&str]) -> (Vec<bool>, usize, usize) {
    let height = rows.len();
    let width = rows[0].len();
    let mut mask = Vec::with_capacity(width * height);
    for row in rows {
        assert_eq!(row.len(), width, "all rows must have equal length");
        for ch in row.chars() {
            match ch {
                '#' | '1' => mask.push(true),
                '.' | '0' => mask.push(false),
                other => panic!("unexpected mask char: {other:?}"),
            }
        }
    }
    (mask, width, height)
}

/// Independent BFS flood-fill reference implementation that labels components
/// consecutively `1..=count` in raster scan order of first pixel.
fn bfs_reference(mask: &[bool], width: usize, height: usize, conn: Connectivity) -> Labels {
    let mut labels = vec![0u32; width * height];
    let mut count = 0u32;
    let mut queue = VecDeque::new();

    let deltas: &[(isize, isize)] = match conn {
        Connectivity::Four => &[(-1, 0), (1, 0), (0, -1), (0, 1)],
        Connectivity::Eight => &[
            (-1, -1),
            (0, -1),
            (1, -1),
            (-1, 0),
            (1, 0),
            (-1, 1),
            (0, 1),
            (1, 1),
        ],
    };

    for sy in 0..height {
        for sx in 0..width {
            let start = sy * width + sx;
            if !mask[start] || labels[start] != 0 {
                continue;
            }
            count += 1;
            labels[start] = count;
            queue.push_back((sx, sy));

            while let Some((cx, cy)) = queue.pop_front() {
                for &(dx, dy) in deltas {
                    let nx = cx as isize + dx;
                    let ny = cy as isize + dy;
                    if nx < 0 || ny < 0 || nx >= width as isize || ny >= height as isize {
                        continue;
                    }
                    let ux = nx as usize;
                    let uy = ny as usize;
                    let nidx = uy * width + ux;
                    if mask[nidx] && labels[nidx] == 0 {
                        labels[nidx] = count;
                        queue.push_back((ux, uy));
                    }
                }
            }
        }
    }

    Labels {
        width,
        height,
        labels,
        count,
    }
}

/// Verifies structural invariants on any valid labeling result and its regions.
fn assert_invariants(mask: &[bool], out: &Labels) {
    assert_eq!(out.labels.len(), out.width * out.height);

    let mut fg_count = 0usize;
    let mut max_seen = 0u32;
    for (&fg, &lbl) in mask.iter().zip(out.labels.iter()) {
        if fg {
            fg_count += 1;
            assert!((1..=out.count).contains(&lbl), "invalid fg label {lbl}");
            // First-occurrence order invariant: first time a new label appears
            // in raster scan order it must equal max_seen + 1.
            if lbl > max_seen {
                assert_eq!(
                    lbl,
                    max_seen + 1,
                    "labels not in consecutive first-occurrence order"
                );
                max_seen = lbl;
            }
        } else {
            assert_eq!(lbl, 0, "background pixel must be labeled 0");
        }
    }
    assert_eq!(max_seen, out.count);

    let regions = out.regions();
    assert_eq!(regions.len(), out.count as usize);

    let mut total_area = 0usize;
    for (i, r) in regions.iter().enumerate() {
        assert_eq!(r.label, (i + 1) as u32);
        assert!(r.area >= 1);
        assert!(r.min_x <= r.max_x);
        assert!(r.max_x < out.width);
        assert!(r.min_y <= r.max_y);
        assert!(r.max_y < out.height);
        assert!((r.min_x as f64..=r.max_x as f64).contains(&r.centroid.0));
        assert!((r.min_y as f64..=r.max_y as f64).contains(&r.centroid.1));
        total_area += r.area;

        // Verify bounding box contains all pixels of this region and is tight.
        let mut hit_min_x = false;
        let mut hit_max_x = false;
        let mut hit_min_y = false;
        let mut hit_max_y = false;
        let mut count_px = 0usize;
        let mut sum_x = 0usize;
        let mut sum_y = 0usize;

        for y in 0..out.height {
            for x in 0..out.width {
                if out.labels[y * out.width + x] == r.label {
                    assert!((r.min_x..=r.max_x).contains(&x));
                    assert!((r.min_y..=r.max_y).contains(&y));
                    hit_min_x |= x == r.min_x;
                    hit_max_x |= x == r.max_x;
                    hit_min_y |= y == r.min_y;
                    hit_max_y |= y == r.max_y;
                    count_px += 1;
                    sum_x += x;
                    sum_y += y;
                }
            }
        }
        assert_eq!(count_px, r.area);
        assert!(hit_min_x && hit_max_x && hit_min_y && hit_max_y);
        assert!((r.centroid.0 - (sum_x as f64 / count_px as f64)).abs() <= 1e-12);
        assert!((r.centroid.1 - (sum_y as f64 / count_px as f64)).abs() <= 1e-12);
    }

    assert_eq!(total_area, fg_count);
}

#[test]
fn empty_all_background_mask() {
    let mask = vec![false; 6 * 5];
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, 6, 5, conn).expect("all-background mask");
        assert_eq!(out.count, 0);
        assert_eq!(out.width, 6);
        assert_eq!(out.height, 5);
        assert!(out.labels.iter().all(|&v| v == 0));
        assert!(out.regions().is_empty());
        assert_invariants(&mask, &out);
    }
}

#[test]
fn full_all_foreground_mask() {
    let mask = vec![true; 7 * 4];
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, 7, 4, conn).expect("all-foreground mask");
        assert_eq!(out.count, 1);
        assert!(out.labels.iter().all(|&v| v == 1));
        let regions = out.regions();
        assert_eq!(regions.len(), 1);
        assert_eq!(
            regions[0],
            Region {
                label: 1,
                area: 28,
                min_x: 0,
                min_y: 0,
                max_x: 6,
                max_y: 3,
                centroid: (3.0, 1.5),
            }
        );
        assert_invariants(&mask, &out);
    }
}

#[test]
fn single_pixel_masks() {
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let fg = label(&[true], 1, 1, conn).expect("1x1 fg");
        assert_eq!(fg.count, 1);
        assert_eq!(fg.labels, vec![1]);
        assert_eq!(
            fg.regions(),
            vec![Region {
                label: 1,
                area: 1,
                min_x: 0,
                min_y: 0,
                max_x: 0,
                max_y: 0,
                centroid: (0.0, 0.0),
            }]
        );

        let bg = label(&[false], 1, 1, conn).expect("1x1 bg");
        assert_eq!(bg.count, 0);
        assert_eq!(bg.labels, vec![0]);
        assert!(bg.regions().is_empty());

        let mut grid = vec![false; 5 * 5];
        grid[3 * 5 + 2] = true;
        let isolated = label(&grid, 5, 5, conn).expect("isolated pixel");
        assert_eq!(isolated.count, 1);
        assert_eq!(
            isolated.regions(),
            vec![Region {
                label: 1,
                area: 1,
                min_x: 2,
                min_y: 3,
                max_x: 2,
                max_y: 3,
                centroid: (2.0, 3.0),
            }]
        );
    }
}

#[test]
fn two_diagonal_pixels() {
    let (mask_tl_br, w, h) = parse_mask(&["#.", ".#"]);
    let four = label(&mask_tl_br, w, h, Connectivity::Four).expect("4-conn diagonal");
    assert_eq!(four.count, 2);
    assert_eq!(four.labels, vec![1, 0, 0, 2]);
    assert_invariants(&mask_tl_br, &four);

    let eight = label(&mask_tl_br, w, h, Connectivity::Eight).expect("8-conn diagonal");
    assert_eq!(eight.count, 1);
    assert_eq!(eight.labels, vec![1, 0, 0, 1]);
    assert_invariants(&mask_tl_br, &eight);

    // Anti-diagonal (tests top-right neighbor connection in pass 1).
    let (mask_tr_bl, w2, h2) = parse_mask(&[".#", "#."]);
    let four_anti = label(&mask_tr_bl, w2, h2, Connectivity::Four).expect("4-conn anti-diagonal");
    assert_eq!(four_anti.count, 2);
    assert_eq!(four_anti.labels, vec![0, 1, 2, 0]);

    let eight_anti = label(&mask_tr_bl, w2, h2, Connectivity::Eight).expect("8-conn anti-diagonal");
    assert_eq!(eight_anti.count, 1);
    assert_eq!(eight_anti.labels, vec![0, 1, 1, 0]);
}

#[test]
fn checkerboard_8x8() {
    let mut mask = vec![false; 64];
    for y in 0..8 {
        for x in 0..8 {
            mask[y * 8 + x] = (x + y) % 2 == 0;
        }
    }

    let four = label(&mask, 8, 8, Connectivity::Four).expect("checkerboard 4-conn");
    assert_eq!(four.count, 32);
    assert_eq!(four.regions().len(), 32);
    assert!(four.regions().iter().all(|r| r.area == 1));
    assert_invariants(&mask, &four);

    let eight = label(&mask, 8, 8, Connectivity::Eight).expect("checkerboard 8-conn");
    assert_eq!(eight.count, 1);
    assert_eq!(eight.regions().len(), 1);
    assert_eq!(eight.regions()[0].area, 32);
    assert_invariants(&mask, &eight);

    // Inverted parity checkerboard also yields Four: 32, Eight: 1.
    let inv: Vec<bool> = mask.iter().map(|&b| !b).collect();
    assert_eq!(label(&inv, 8, 8, Connectivity::Four).unwrap().count, 32);
    assert_eq!(label(&inv, 8, 8, Connectivity::Eight).unwrap().count, 1);
}

#[test]
fn u_shape_requires_union_merge() {
    let (mask, w, h) = parse_mask(&["#...#", "#...#", "#...#", "#####"]);
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, w, h, conn).expect("u-shape");
        assert_eq!(out.count, 1);
        assert_eq!(out.regions()[0].area, 11);
        assert_eq!(out.regions()[0].min_x, 0);
        assert_eq!(out.regions()[0].max_x, 4);
        assert_eq!(out.regions()[0].min_y, 0);
        assert_eq!(out.regions()[0].max_y, 3);
        assert_eq!(out, bfs_reference(&mask, w, h, conn));
        assert_invariants(&mask, &out);
    }
}

#[test]
fn w_shape_comb_cascaded_union_merges() {
    let (mask, w, h) = parse_mask(&[
        "#.#.#.#.#",
        "#.#.#.#.#",
        "###.#.###",
        "..#.#.#..",
        "..#####..",
    ]);
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, w, h, conn).expect("comb shape");
        let expected = bfs_reference(&mask, w, h, conn);
        assert_eq!(out, expected);
        assert_eq!(out.count, 1);
        assert_invariants(&mask, &out);
    }
}

#[test]
fn spiral_single_component() {
    let (mask, w, h) = parse_mask(&[
        "#########",
        "........#",
        "#######.#",
        "#.....#.#",
        "#.###.#.#",
        "#.#...#.#",
        "#.#####.#",
        "#.......#",
        "#########",
    ]);
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, w, h, conn).expect("spiral");
        assert_eq!(out.count, 1);
        assert_eq!(out, bfs_reference(&mask, w, h, conn));
        assert_invariants(&mask, &out);
    }
}

#[test]
fn nested_ring_with_hole_and_inner_blob() {
    let (mask, w, h) = parse_mask(&[
        "#######", "#.....#", "#.###.#", "#.#.#.#", "#.###.#", "#.....#", "#######",
    ]);
    // Outer ring (7x7 perimeter) is label 1; inner 3x3 ring (with center hole) is label 2.
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&mask, w, h, conn).expect("nested rings");
        assert_eq!(out.count, 2);
        assert_eq!(out, bfs_reference(&mask, w, h, conn));
        let regions = out.regions();
        assert_eq!(regions.len(), 2);
        // Outer ring: 7*7 - 5*5 = 24 pixels, centered at (3, 3)
        assert_eq!(
            regions[0],
            Region {
                label: 1,
                area: 24,
                min_x: 0,
                min_y: 0,
                max_x: 6,
                max_y: 6,
                centroid: (3.0, 3.0),
            }
        );
        // Inner ring: 3*3 - 1 = 8 pixels, centered at (3, 3)
        assert_eq!(
            regions[1],
            Region {
                label: 2,
                area: 8,
                min_x: 2,
                min_y: 2,
                max_x: 4,
                max_y: 4,
                centroid: (3.0, 3.0),
            }
        );
        assert_invariants(&mask, &out);
    }

    // Ring with solid inner dot at center: ring is 1, inner dot is 2.
    let (ring_dot, rw, rh) = parse_mask(&["#####", "#...#", "#.#.#", "#...#", "#####"]);
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&ring_dot, rw, rh, conn).expect("ring and dot");
        assert_eq!(out.count, 2);
        let regions = out.regions();
        assert_eq!(regions[0].area, 16);
        assert_eq!(regions[1].area, 1);
        assert_eq!(regions[1].centroid, (2.0, 2.0));
    }
}

#[test]
fn first_occurrence_raster_scan_order() {
    // Component A starts at (4, 0) via an upper arm even though its main body is below.
    // Component B starts at (0, 1).
    // Component C starts at (2, 2).
    // Even though A merges with a branch starting at (6, 0), A's first pixel is (4, 0) -> label 1.
    let (mask, w, h) = parse_mask(&["....#.#", "#...###", "#.#....", ".......", "##...##"]);
    let out = label(&mask, w, h, Connectivity::Four).expect("first occurrence order");
    assert_eq!(out, bfs_reference(&mask, w, h, Connectivity::Four));
    assert_eq!(out.count, 5);
    // Label 1: top-right U/H block first seen at (4, 0)
    assert_eq!(out.labels[4], 1);
    assert_eq!(out.labels[6], 1);
    // Label 2: left vertical bar first seen at (0, 1)
    assert_eq!(out.labels[w], 2);
    // Label 3: isolated pixel at (2, 2)
    assert_eq!(out.labels[2 * w + 2], 3);
    // Label 4: bottom-left pair first seen at (0, 4)
    assert_eq!(out.labels[4 * w], 4);
    // Label 5: bottom-right pair first seen at (5, 4)
    assert_eq!(out.labels[4 * w + 5], 5);
    assert_invariants(&mask, &out);
}

#[test]
fn regions_area_bbox_centroid_exact() {
    // Three distinct components with hand-verified geometry:
    // Label 1: L-shape at (1,0), (1,1), (2,1) -> area 3, bbox [1..=2, 0..=1],
    //          centroid ((1+1+2)/3, (0+1+1)/3) = (4/3, 2/3)
    // Label 2: 2x2 square at (4..=5, 0..=1) -> area 4, bbox [4..=5, 0..=1],
    //          centroid (4.5, 0.5)
    // Label 3: horizontal bar at (0..=3, 3) -> area 4, bbox [0..=3, 3..=3],
    //          centroid (1.5, 3.0)
    let (mask, w, h) = parse_mask(&[".#..##", ".##.##", "......", "####.."]);
    let out = label(&mask, w, h, Connectivity::Four).expect("regions exact");
    assert_eq!(out.count, 3);
    let regions = out.regions();
    assert_eq!(regions.len(), 3);

    assert_eq!(regions[0].label, 1);
    assert_eq!(regions[0].area, 3);
    assert_eq!(
        (
            regions[0].min_x,
            regions[0].min_y,
            regions[0].max_x,
            regions[0].max_y
        ),
        (1, 0, 2, 1)
    );
    assert!((regions[0].centroid.0 - 4.0 / 3.0).abs() < 1e-12);
    assert!((regions[0].centroid.1 - 2.0 / 3.0).abs() < 1e-12);

    assert_eq!(
        regions[1],
        Region {
            label: 2,
            area: 4,
            min_x: 4,
            min_y: 0,
            max_x: 5,
            max_y: 1,
            centroid: (4.5, 0.5),
        }
    );

    assert_eq!(
        regions[2],
        Region {
            label: 3,
            area: 4,
            min_x: 0,
            min_y: 3,
            max_x: 3,
            max_y: 3,
            centroid: (1.5, 3.0),
        }
    );
}

#[test]
fn filter_min_area_relabels_consecutively() {
    // 5 components with areas: 1, 4, 2, 6, 3 (in raster scan order).
    let (mask, w, h) = parse_mask(&[
        "#..##.", "...##.", "##....", "......", "###...", "###.##", "....#.",
    ]);
    let out = label(&mask, w, h, Connectivity::Four).expect("filter base");
    let base_regions = out.regions();
    let areas: Vec<usize> = base_regions.iter().map(|r| r.area).collect();
    assert_eq!(areas, vec![1, 4, 2, 6, 3]);

    // Filter min_area = 3 -> keeps original labels 2 (area 4), 4 (area 6), 5 (area 3)
    // relabeled consecutively as 1, 2, 3.
    let filtered = out.filter_min_area(3);
    assert_eq!(filtered.width, w);
    assert_eq!(filtered.height, h);
    assert_eq!(filtered.count, 3);
    let f_regions = filtered.regions();
    assert_eq!(f_regions.len(), 3);
    assert_eq!(f_regions[0].label, 1);
    assert_eq!(f_regions[0].area, 4);
    assert_eq!(f_regions[0].centroid, base_regions[1].centroid);
    assert_eq!(f_regions[1].label, 2);
    assert_eq!(f_regions[1].area, 6);
    assert_eq!(f_regions[1].centroid, base_regions[3].centroid);
    assert_eq!(f_regions[2].label, 3);
    assert_eq!(f_regions[2].area, 3);
    assert_eq!(f_regions[2].centroid, base_regions[4].centroid);

    // Every surviving pixel matches its expected remapped label, removed pixels are 0.
    for (&orig, &kept) in out.labels.iter().zip(filtered.labels.iter()) {
        match orig {
            0 | 1 | 3 => assert_eq!(kept, 0),
            2 => assert_eq!(kept, 1),
            4 => assert_eq!(kept, 2),
            5 => assert_eq!(kept, 3),
            other => panic!("unexpected label {other}"),
        }
    }

    // Re-applying filter_min_area(3) is idempotent.
    assert_eq!(filtered.filter_min_area(3), filtered);
}

#[test]
fn filter_min_area_edge_cases() {
    let (mask, w, h) = parse_mask(&["#.#", "...", "###"]);
    let out = label(&mask, w, h, Connectivity::Four).expect("filter edge base");
    assert_eq!(out.count, 3);

    // min_area == 0 and min_area == 1 preserve everything.
    assert_eq!(out.filter_min_area(0), out);
    assert_eq!(out.filter_min_area(1), out);

    // min_area == 3 keeps only the bottom bar of area 3.
    let only_bar = out.filter_min_area(3);
    assert_eq!(only_bar.count, 1);
    assert_eq!(only_bar.regions()[0].area, 3);

    // min_area == 4 removes everything.
    let none = out.filter_min_area(4);
    assert_eq!(none.count, 0);
    assert!(none.labels.iter().all(|&v| v == 0));
    assert!(none.regions().is_empty());

    // Filtering an already-empty Labels stays empty.
    assert_eq!(none.filter_min_area(1), none);
}

#[test]
fn label_u8_threshold_boundary() {
    // Pixel >= threshold is foreground; pixel < threshold is background.
    #[rustfmt::skip]
    let gray: Vec<u8> = vec![
        127, 128, 127, 200,
        128, 127, 255, 127,
        0,   127, 127, 128,
    ];
    let expected_mask: Vec<bool> = gray.iter().map(|&v| v >= 128).collect();

    for conn in [Connectivity::Four, Connectivity::Eight] {
        let from_u8 = label_u8(&gray, 4, 3, 128, conn).expect("label_u8 threshold 128");
        let from_bool = label(&expected_mask, 4, 3, conn).expect("label bool equivalent");
        assert_eq!(from_u8, from_bool);
        assert_invariants(&expected_mask, &from_u8);
    }

    // Threshold 0 makes every pixel foreground (>= 0).
    let all_fg = label_u8(&gray, 4, 3, 0, Connectivity::Four).expect("threshold 0");
    assert_eq!(all_fg.count, 1);
    assert_eq!(all_fg.regions()[0].area, 12);

    // Threshold 255 makes only pixel value 255 foreground (at (2, 1)).
    let only_max = label_u8(&gray, 4, 3, 255, Connectivity::Four).expect("threshold 255");
    assert_eq!(only_max.count, 1);
    assert_eq!(
        only_max.regions(),
        vec![Region {
            label: 1,
            area: 1,
            min_x: 2,
            min_y: 1,
            max_x: 2,
            max_y: 1,
            centroid: (2.0, 1.0),
        }]
    );
}

#[test]
fn one_by_n_and_n_by_one_images() {
    // 1xN (single column, height = 9)
    let col = vec![true, true, false, true, false, false, true, true, true];
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&col, 1, 9, conn).expect("1x9");
        assert_eq!(out.count, 3);
        assert_eq!(out.labels, vec![1, 1, 0, 2, 0, 0, 3, 3, 3]);
        let regions = out.regions();
        assert_eq!(regions[0].area, 2);
        assert_eq!(regions[0].centroid, (0.0, 0.5));
        assert_eq!(regions[1].area, 1);
        assert_eq!(regions[1].centroid, (0.0, 3.0));
        assert_eq!(regions[2].area, 3);
        assert_eq!(regions[2].centroid, (0.0, 7.0));
        assert_invariants(&col, &out);
    }

    // Nx1 (single row, width = 9)
    let row = vec![false, true, true, false, true, true, true, false, true];
    for conn in [Connectivity::Four, Connectivity::Eight] {
        let out = label(&row, 9, 1, conn).expect("9x1");
        assert_eq!(out.count, 3);
        assert_eq!(out.labels, vec![0, 1, 1, 0, 2, 2, 2, 0, 3]);
        let regions = out.regions();
        assert_eq!(regions[0].area, 2);
        assert_eq!(regions[0].centroid, (1.5, 0.0));
        assert_eq!(regions[1].area, 3);
        assert_eq!(regions[1].centroid, (5.0, 0.0));
        assert_eq!(regions[2].area, 1);
        assert_eq!(regions[2].centroid, (8.0, 0.0));
        assert_invariants(&row, &out);
    }
}

#[test]
fn bfs_crosscheck_100_seeded_random_masks_both_connectivities() {
    let mut rng = Lcg::new(0x5EED_6291_3000_0001);
    for case in 0..100 {
        let width = 1 + rng.next_range(24);
        let height = 1 + rng.next_range(24);
        // Vary density across sparse, balanced, and dense masks.
        let density = match case % 5 {
            0 => 15,
            1 => 35,
            2 => 50,
            3 => 65,
            _ => 85,
        };
        let mask: Vec<bool> = (0..width * height)
            .map(|_| rng.next_bool(density))
            .collect();

        for conn in [Connectivity::Four, Connectivity::Eight] {
            let actual = label(&mask, width, height, conn).expect("random mask");
            let expected = bfs_reference(&mask, width, height, conn);
            assert_eq!(
                actual, expected,
                "mismatch on case {case} ({width}x{height}, {conn:?})"
            );
            assert_invariants(&mask, &actual);
        }
    }
}

#[test]
fn eight_count_less_or_equal_four_count_property() {
    let mut rng = Lcg::new(0x00C0_FFEE_2913_8888);
    for case in 0..100 {
        let width = 1 + rng.next_range(30);
        let height = 1 + rng.next_range(30);
        let density = 10 + (case % 9) as u32 * 10;
        let mask: Vec<bool> = (0..width * height)
            .map(|_| rng.next_bool(density))
            .collect();

        let four = label(&mask, width, height, Connectivity::Four).expect("4-conn");
        let eight = label(&mask, width, height, Connectivity::Eight).expect("8-conn");
        assert!(
            eight.count <= four.count,
            "case {case}: eight count ({}) > four count ({})",
            eight.count,
            four.count
        );
    }
}

#[test]
fn eight_connectivity_top_right_and_multi_way_merge() {
    // Row 0 has two separate runs at (0,0) and (2,0).
    // Row 1 pixel at (1,1) bridges both top-left (0,0) and top-right (2,0) in 8-conn.
    // Row 2 pixel at (0,2) connects to (1,1) via top-right only.
    let (mask, w, h) = parse_mask(&["#.#", ".#.", "#.."]);
    let four = label(&mask, w, h, Connectivity::Four).expect("4-conn");
    assert_eq!(four.count, 4);
    assert_eq!(four, bfs_reference(&mask, w, h, Connectivity::Four));

    let eight = label(&mask, w, h, Connectivity::Eight).expect("8-conn");
    assert_eq!(eight.count, 1);
    assert_eq!(eight, bfs_reference(&mask, w, h, Connectivity::Eight));
}

#[test]
fn error_size_mismatch() {
    assert_eq!(
        label(&[true, false], 2, 2, Connectivity::Four),
        Err(LabelError::SizeMismatch)
    );
    assert_eq!(
        label(&[true; 5], 2, 2, Connectivity::Eight),
        Err(LabelError::SizeMismatch)
    );
    assert_eq!(
        label(&[], 1, 1, Connectivity::Four),
        Err(LabelError::SizeMismatch)
    );
    assert_eq!(
        label_u8(&[10, 20, 30], 2, 2, 128, Connectivity::Four),
        Err(LabelError::SizeMismatch)
    );
}

#[test]
fn error_zero_dimension() {
    for (w, h) in [(0, 0), (0, 5), (5, 0), (0, usize::MAX), (usize::MAX, 0)] {
        assert_eq!(
            label(&[], w, h, Connectivity::Four),
            Err(LabelError::ZeroDimension)
        );
        assert_eq!(
            label(&[true], w, h, Connectivity::Eight),
            Err(LabelError::ZeroDimension)
        );
        assert_eq!(
            label_u8(&[], w, h, 100, Connectivity::Four),
            Err(LabelError::ZeroDimension)
        );
    }
}

#[test]
fn error_too_large_overflow_and_over_2_pow_31() {
    // Multiplication overflow
    assert_eq!(
        label(&[], usize::MAX, 2, Connectivity::Four),
        Err(LabelError::TooLarge)
    );
    assert_eq!(
        label(&[], (usize::MAX / 2) + 2, 2, Connectivity::Eight),
        Err(LabelError::TooLarge)
    );

    // Exceeds 2^31 without overflowing usize (on 64-bit) or overflows on 32-bit
    let just_over_w = (1usize << 31) + 1;
    assert_eq!(
        label(&[], just_over_w, 1, Connectivity::Four),
        Err(LabelError::TooLarge)
    );
    assert_eq!(
        label(&[], 1usize << 16, (1usize << 15) + 1, Connectivity::Eight),
        Err(LabelError::TooLarge)
    );
    assert_eq!(
        label_u8(&[], just_over_w, 1, 1, Connectivity::Four),
        Err(LabelError::TooLarge)
    );

    // Exactly 2^31 passes the TooLarge check and fails SizeMismatch instead.
    assert_eq!(
        label(&[], 1usize << 31, 1, Connectivity::Four),
        Err(LabelError::SizeMismatch)
    );
}

#[test]
fn manual_labels_no_panic_defensive() {
    // Manually constructed Labels with zero dimension or inflated count must not panic or OOM.
    let empty = Labels {
        width: 0,
        height: 0,
        labels: Vec::new(),
        count: 0,
    };
    assert!(empty.regions().is_empty());
    assert_eq!(empty.filter_min_area(1).count, 0);

    let sparse = Labels {
        width: 3,
        height: 1,
        labels: vec![10, 0, 5],
        count: u32::MAX,
    };
    let regs = sparse.regions();
    assert_eq!(regs.len(), 2);
    assert_eq!(regs[0].label, 5);
    assert_eq!(regs[1].label, 10);
    let filtered = sparse.filter_min_area(1);
    assert_eq!(filtered.count, 2);
    assert_eq!(filtered.labels, vec![1, 0, 2]);
}

#[test]
fn determinism_across_repeated_invocations() {
    let mut rng = Lcg::new(0xDEAD_BEEF_1234_5678);
    let width = 37;
    let height = 29;
    let mask: Vec<bool> = (0..width * height).map(|_| rng.next_bool(48)).collect();

    for conn in [Connectivity::Four, Connectivity::Eight] {
        let first = label(&mask, width, height, conn).expect("first run");
        let first_regions = first.regions();
        let first_filtered = first.filter_min_area(5);

        for _ in 0..10 {
            let again = label(&mask, width, height, conn).expect("repeat run");
            assert_eq!(again, first);
            assert_eq!(again.regions(), first_regions);
            assert_eq!(again.filter_min_area(5), first_filtered);
        }
    }
}

#[test]
fn label_error_display_and_error_trait() {
    let errors: [LabelError; 3] = [
        LabelError::ZeroDimension,
        LabelError::SizeMismatch,
        LabelError::TooLarge,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
