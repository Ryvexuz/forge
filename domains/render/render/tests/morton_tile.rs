//! Tests for `render::morton_tile`: Morton encode/decode and the screen tile binner.

use render::morton_tile::{
    MORTON3_COORD_LIMIT, MortonError, TileGrid, TileRange, morton2_decode, morton2_encode,
    morton3_decode, morton3_encode,
};

/// Fixed 64-bit LCG (Knuth MMIX constants) so the sweeps are reproducible everywhere.
struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }
}

/// Bit-by-bit reference interleave, used only to cross-check the magic-mask fast path.
fn reference_morton2(x: u32, y: u32) -> u64 {
    let mut code = 0u64;
    for bit in 0..32 {
        code |= u64::from((x >> bit) & 1) << (2 * bit);
        code |= u64::from((y >> bit) & 1) << (2 * bit + 1);
    }
    code
}

fn reference_morton3(x: u32, y: u32, z: u32) -> u64 {
    let mut code = 0u64;
    for bit in 0..21 {
        code |= u64::from((x >> bit) & 1) << (3 * bit);
        code |= u64::from((y >> bit) & 1) << (3 * bit + 1);
        code |= u64::from((z >> bit) & 1) << (3 * bit + 2);
    }
    code
}

/// Brute-force reference: does triangle `tri`'s half-open AABB overlap tile `(tx, ty)` on screen?
fn reference_overlaps(grid: &TileGrid, tri: &[[f32; 2]; 3], tx: u32, ty: u32) -> bool {
    let min_x = tri.iter().map(|v| v[0]).fold(f32::INFINITY, f32::min) as f64;
    let max_x = tri.iter().map(|v| v[0]).fold(f32::NEG_INFINITY, f32::max) as f64;
    let min_y = tri.iter().map(|v| v[1]).fold(f32::INFINITY, f32::min) as f64;
    let max_y = tri.iter().map(|v| v[1]).fold(f32::NEG_INFINITY, f32::max) as f64;
    let t = grid.tile_px() as f64;
    let tile_x0 = tx as f64 * t;
    let tile_x1 = ((tx + 1) as f64 * t).min(grid.width_px() as f64);
    let tile_y0 = ty as f64 * t;
    let tile_y1 = ((ty + 1) as f64 * t).min(grid.height_px() as f64);
    min_x < tile_x1 && max_x > tile_x0 && min_y < tile_y1 && max_y > tile_y0
}

#[test]
fn morton2_known_codes() {
    assert_eq!(morton2_encode(0, 0), 0);
    assert_eq!(morton2_encode(1, 0), 1);
    assert_eq!(morton2_encode(0, 1), 2);
    assert_eq!(morton2_encode(1, 1), 3);
    assert_eq!(morton2_encode(2, 0), 4);
    assert_eq!(morton2_encode(3, 3), 15);
    assert_eq!(morton2_encode(4, 4), 48);
    assert_eq!(morton2_encode(u32::MAX, 0), 0x5555_5555_5555_5555);
    assert_eq!(morton2_encode(0, u32::MAX), 0xAAAA_AAAA_AAAA_AAAA);
}

#[test]
fn morton2_decode_known_codes() {
    assert_eq!(morton2_decode(0), (0, 0));
    assert_eq!(morton2_decode(1), (1, 0));
    assert_eq!(morton2_decode(2), (0, 1));
    assert_eq!(morton2_decode(15), (3, 3));
    assert_eq!(morton2_decode(48), (4, 4));
}

#[test]
fn morton2_u32_max_round_trip() {
    assert_eq!(morton2_encode(u32::MAX, u32::MAX), u64::MAX);
    assert_eq!(morton2_decode(u64::MAX), (u32::MAX, u32::MAX));
    for &(x, y) in &[
        (u32::MAX, 0),
        (0, u32::MAX),
        (u32::MAX, 1),
        (0x8000_0000, 0x7FFF_FFFF),
    ] {
        assert_eq!(morton2_decode(morton2_encode(x, y)), (x, y));
    }
}

#[test]
fn morton3_known_codes() {
    assert_eq!(morton3_encode(0, 0, 0), Ok(0));
    assert_eq!(morton3_encode(1, 0, 0), Ok(1));
    assert_eq!(morton3_encode(0, 1, 0), Ok(2));
    assert_eq!(morton3_encode(0, 0, 1), Ok(4));
    assert_eq!(morton3_encode(1, 1, 1), Ok(7));
    assert_eq!(morton3_encode(2, 0, 0), Ok(8));
    assert_eq!(morton3_encode(3, 3, 3), Ok(63));
    let max = MORTON3_COORD_LIMIT - 1;
    assert_eq!(morton3_encode(max, max, max), Ok((1u64 << 63) - 1));
    assert_eq!(morton3_encode(max, 0, 0), Ok(0x1249_2492_4924_9249));
}

#[test]
fn morton3_decode_known_codes() {
    assert_eq!(morton3_decode(7), (1, 1, 1));
    assert_eq!(morton3_decode(63), (3, 3, 3));
    let max = MORTON3_COORD_LIMIT - 1;
    assert_eq!(morton3_decode((1u64 << 63) - 1), (max, max, max));
    // Bit 63 is outside the 63-bit payload and is ignored.
    assert_eq!(morton3_decode(u64::MAX), (max, max, max));
}

#[test]
fn morton3_range_limit_error() {
    let limit = MORTON3_COORD_LIMIT;
    assert_eq!(limit, 1 << 21);
    assert!(morton3_encode(limit - 1, limit - 1, limit - 1).is_ok());
    assert_eq!(
        morton3_encode(limit, 0, 0),
        Err(MortonError::CoordOutOfRange)
    );
    assert_eq!(
        morton3_encode(0, limit, 0),
        Err(MortonError::CoordOutOfRange)
    );
    assert_eq!(
        morton3_encode(0, 0, limit),
        Err(MortonError::CoordOutOfRange)
    );
    assert_eq!(
        morton3_encode(u32::MAX, u32::MAX, u32::MAX),
        Err(MortonError::CoordOutOfRange)
    );
}

#[test]
fn morton2_lcg_round_trip_matches_reference() {
    let mut rng = Lcg(0x5EED_2506);
    for _ in 0..20_000 {
        let x = rng.next_u32();
        let y = rng.next_u32();
        let code = morton2_encode(x, y);
        assert_eq!(code, reference_morton2(x, y), "x={x} y={y}");
        assert_eq!(morton2_decode(code), (x, y));
        let raw = rng.next_u64();
        let (dx, dy) = morton2_decode(raw);
        assert_eq!(morton2_encode(dx, dy), raw);
    }
}

#[test]
fn morton3_lcg_round_trip_matches_reference() {
    let mut rng = Lcg(0xC0DE_0003);
    let mask = MORTON3_COORD_LIMIT - 1;
    for _ in 0..20_000 {
        let x = rng.next_u32() & mask;
        let y = rng.next_u32() & mask;
        let z = rng.next_u32() & mask;
        let code = morton3_encode(x, y, z).unwrap();
        assert_eq!(code, reference_morton3(x, y, z), "x={x} y={y} z={z}");
        assert_eq!(morton3_decode(code), (x, y, z));
        let raw = rng.next_u64() >> 1;
        let (dx, dy, dz) = morton3_decode(raw);
        assert_eq!(morton3_encode(dx, dy, dz), Ok(raw));
    }
}

#[test]
fn morton2_exhaustive_small_round_trip() {
    for y in 0..256u32 {
        for x in 0..256u32 {
            let code = morton2_encode(x, y);
            assert!(code < 65_536);
            assert_eq!(morton2_decode(code), (x, y));
        }
    }
}

#[test]
fn sorted_codes_match_z_curve_on_4x4() {
    // The Z-curve visit order on a 4x4 grid, written out by hand.
    let expected: [(u32, u32); 16] = [
        (0, 0),
        (1, 0),
        (0, 1),
        (1, 1),
        (2, 0),
        (3, 0),
        (2, 1),
        (3, 1),
        (0, 2),
        (1, 2),
        (0, 3),
        (1, 3),
        (2, 2),
        (3, 2),
        (2, 3),
        (3, 3),
    ];
    let mut cells: Vec<(u32, u32)> = (0..4).flat_map(|y| (0..4).map(move |x| (x, y))).collect();
    cells.sort_by_key(|&(x, y)| morton2_encode(x, y));
    assert_eq!(cells, expected);
    for (i, &(x, y)) in expected.iter().enumerate() {
        assert_eq!(morton2_encode(x, y), i as u64);
    }
    let grid = TileGrid::new(64, 64, 16).unwrap();
    assert_eq!(grid.morton_order(), expected.to_vec());
}

#[test]
fn morton_order_preserves_quadrant_nesting() {
    // On a 2^k grid every aligned 2^j block occupies one contiguous run of 4^j codes.
    let side = 16u32;
    for level in 1..=4u32 {
        let block = 1u32 << level;
        for by in (0..side).step_by(block as usize) {
            for bx in (0..side).step_by(block as usize) {
                let mut codes: Vec<u64> = (by..by + block)
                    .flat_map(|y| (bx..bx + block).map(move |x| morton2_encode(x, y)))
                    .collect();
                codes.sort_unstable();
                let first = codes[0];
                assert_eq!(first % u64::from(block * block), 0);
                for (i, code) in codes.iter().enumerate() {
                    assert_eq!(*code, first + i as u64);
                }
            }
        }
    }
}

#[test]
fn tile_counts_with_non_divisible_size() {
    let grid = TileGrid::new(100, 50, 16).unwrap();
    assert_eq!(grid.tiles_x(), 7);
    assert_eq!(grid.tiles_y(), 4);
    assert_eq!(grid.tile_count(), 28);
    let exact = TileGrid::new(64, 32, 16).unwrap();
    assert_eq!((exact.tiles_x(), exact.tiles_y()), (4, 2));
    let tiny = TileGrid::new(1, 1, 64).unwrap();
    assert_eq!((tiny.tiles_x(), tiny.tiles_y()), (1, 1));
    assert_eq!(grid.tile_index(6, 3), Some(27));
    assert_eq!(grid.tile_index(7, 0), None);
    assert_eq!(grid.tile_index(0, 4), None);
}

#[test]
fn zero_tile_and_zero_dimension_errors() {
    assert_eq!(TileGrid::new(64, 64, 0), Err(MortonError::ZeroTile));
    assert_eq!(TileGrid::new(0, 64, 16), Err(MortonError::ZeroDimension));
    assert_eq!(TileGrid::new(64, 0, 16), Err(MortonError::ZeroDimension));
    assert_eq!(TileGrid::new(0, 0, 0), Err(MortonError::ZeroDimension));
}

#[test]
fn too_many_tiles_is_out_of_range() {
    assert_eq!(
        TileGrid::new(u32::MAX, u32::MAX, 1),
        Err(MortonError::CoordOutOfRange)
    );
    // 65_536 x 65_536 tiles is one more than a u32 index can address.
    assert_eq!(
        TileGrid::new(u32::MAX, u32::MAX, 1 << 16),
        Err(MortonError::CoordOutOfRange)
    );
    let ok = TileGrid::new(u32::MAX, u32::MAX, 1 << 17).unwrap();
    assert_eq!((ok.tiles_x(), ok.tiles_y()), (32_768, 32_768));
}

#[test]
fn bin_fully_inside_box() {
    let grid = TileGrid::new(128, 128, 16).unwrap();
    let range = grid.bin_aabb([20.0, 35.5], [50.0, 60.0]).unwrap();
    assert_eq!(
        range,
        TileRange {
            x0: 1,
            y0: 2,
            x1: 4,
            y1: 4
        }
    );
    assert_eq!(range.len(), 6);
    assert!(range.contains(3, 3));
    assert!(!range.contains(4, 3));
    let single = grid.bin_aabb([17.0, 17.0], [18.0, 18.0]).unwrap();
    assert_eq!(single.len(), 1);
    assert!(single.contains(1, 1));
}

#[test]
fn edge_touching_boxes_are_half_open() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    // Right/bottom edges exactly on a tile boundary do not reach the next tile.
    let left = grid.bin_aabb([0.0, 0.0], [16.0, 16.0]).unwrap();
    assert_eq!(
        left,
        TileRange {
            x0: 0,
            y0: 0,
            x1: 1,
            y1: 1
        }
    );
    // Left/top edges exactly on a boundary start in that tile.
    let right = grid.bin_aabb([16.0, 32.0], [32.0, 48.0]).unwrap();
    assert_eq!(
        right,
        TileRange {
            x0: 1,
            y0: 2,
            x1: 2,
            y1: 3
        }
    );
    // Crossing the boundary by a tiny amount reaches the next tile.
    let over = grid.bin_aabb([0.0, 0.0], [16.001, 15.0]).unwrap();
    assert_eq!((over.x0, over.x1, over.y0, over.y1), (0, 2, 0, 1));
    // Zero-extent boxes cover no pixels.
    assert!(
        grid.bin_aabb([10.0, 10.0], [10.0, 20.0])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn off_screen_box_is_empty() {
    let grid = TileGrid::new(100, 50, 16).unwrap();
    let cases = [
        ([-50.0, 10.0], [-1.0, 20.0]),
        ([10.0, -50.0], [20.0, 0.0]),
        ([100.0, 10.0], [200.0, 20.0]),
        ([10.0, 50.0], [20.0, 90.0]),
        ([-1e30, -1e30], [-1e29, -1e29]),
        ([1e30, 1e30], [1e31, 1e31]),
    ];
    for (min, max) in cases {
        let range = grid.bin_aabb(min, max).unwrap();
        assert!(range.is_empty(), "{min:?}..{max:?} -> {range:?}");
        assert_eq!(range, TileRange::default());
        assert_eq!(range.len(), 0);
    }
}

#[test]
fn partially_off_screen_box_is_clamped() {
    let grid = TileGrid::new(100, 50, 16).unwrap();
    let range = grid.bin_aabb([-40.0, -40.0], [20.0, 5.0]).unwrap();
    assert_eq!((range.x0, range.x1, range.y0, range.y1), (0, 2, 0, 1));
    let far = grid.bin_aabb([90.0, 40.0], [1e30, 1e30]).unwrap();
    assert_eq!((far.x0, far.x1, far.y0, far.y1), (5, 7, 2, 4));
    let all = grid.bin_aabb([-1e30, -1e30], [1e30, 1e30]).unwrap();
    assert_eq!((all.x0, all.x1, all.y0, all.y1), (0, 7, 0, 4));
}

#[test]
fn non_finite_box_errors() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            grid.bin_aabb([bad, 0.0], [10.0, 10.0]),
            Err(MortonError::NonFinite)
        );
        assert_eq!(
            grid.bin_aabb([0.0, bad], [10.0, 10.0]),
            Err(MortonError::NonFinite)
        );
        assert_eq!(
            grid.bin_aabb([0.0, 0.0], [bad, 10.0]),
            Err(MortonError::NonFinite)
        );
        assert_eq!(
            grid.bin_aabb([0.0, 0.0], [10.0, bad]),
            Err(MortonError::NonFinite)
        );
    }
}

#[test]
fn inverted_box_error() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    assert_eq!(
        grid.bin_aabb([10.0, 0.0], [5.0, 10.0]),
        Err(MortonError::InvertedBox)
    );
    assert_eq!(
        grid.bin_aabb([0.0, 10.0], [10.0, 9.999]),
        Err(MortonError::InvertedBox)
    );
    // Off-screen and inverted still fails closed rather than returning an empty range.
    assert_eq!(
        grid.bin_aabb([500.0, 500.0], [400.0, 600.0]),
        Err(MortonError::InvertedBox)
    );
}

#[test]
fn nan_vertex_fails_whole_binning() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    let tris = [
        [[1.0, 1.0], [10.0, 1.0], [1.0, 10.0]],
        [[1.0, 1.0], [f32::NAN, 1.0], [1.0, 10.0]],
    ];
    assert_eq!(grid.bin_triangles(&tris), Err(MortonError::NonFinite));
    let inf = [[[0.0, 0.0], [5.0, f32::INFINITY], [1.0, 1.0]]];
    assert_eq!(grid.bin_triangles(&inf), Err(MortonError::NonFinite));
}

#[test]
fn large_triangle_covers_all_tiles() {
    let grid = TileGrid::new(100, 50, 16).unwrap();
    let tris = [[[-1000.0, -1000.0], [5000.0, -1000.0], [-1000.0, 5000.0]]];
    let bins = grid.bin_triangles(&tris).unwrap();
    assert_eq!(bins.len(), grid.tile_count());
    for bin in &bins {
        assert_eq!(bin, &vec![0]);
    }
}

#[test]
fn per_tile_indices_are_ascending() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    let tris = [
        [[0.0, 0.0], [64.0, 0.0], [0.0, 64.0]],
        [[5.0, 5.0], [10.0, 5.0], [5.0, 10.0]],
        [[30.0, 30.0], [40.0, 30.0], [30.0, 40.0]],
        [[0.0, 0.0], [20.0, 0.0], [0.0, 20.0]],
        [[60.0, 60.0], [63.0, 60.0], [60.0, 63.0]],
    ];
    let bins = grid.bin_triangles(&tris).unwrap();
    assert_eq!(bins[grid.tile_index(0, 0).unwrap()], vec![0, 1, 3]);
    assert_eq!(bins[grid.tile_index(1, 1).unwrap()], vec![0, 2, 3]);
    assert_eq!(bins[grid.tile_index(2, 2).unwrap()], vec![0, 2]);
    assert_eq!(bins[grid.tile_index(3, 3).unwrap()], vec![0, 4]);
    for bin in &bins {
        assert!(bin.windows(2).all(|w| w[0] < w[1]), "{bin:?}");
    }
}

#[test]
fn binning_matches_brute_force_and_is_deterministic() {
    let grid = TileGrid::new(200, 120, 16).unwrap();
    let mut rng = Lcg(0xB1A5_0001);
    let coord = |rng: &mut Lcg| (rng.next_u32() % 3000) as f32 / 10.0 - 50.0;
    let tris: Vec<[[f32; 2]; 3]> = (0..400)
        .map(|_| {
            [
                [coord(&mut rng), coord(&mut rng)],
                [coord(&mut rng), coord(&mut rng)],
                [coord(&mut rng), coord(&mut rng)],
            ]
        })
        .collect();
    let bins = grid.bin_triangles(&tris).unwrap();
    for ty in 0..grid.tiles_y() {
        for tx in 0..grid.tiles_x() {
            let expected: Vec<u32> = tris
                .iter()
                .enumerate()
                .filter(|(_, tri)| reference_overlaps(&grid, tri, tx, ty))
                .map(|(i, _)| i as u32)
                .collect();
            assert_eq!(
                bins[grid.tile_index(tx, ty).unwrap()],
                expected,
                "tile ({tx},{ty})"
            );
        }
    }
    assert_eq!(grid.bin_triangles(&tris).unwrap(), bins);
}

#[test]
fn degenerate_and_off_screen_triangles_are_not_binned() {
    let grid = TileGrid::new(64, 64, 16).unwrap();
    let tris = [
        [[-30.0, -30.0], [-10.0, -30.0], [-30.0, -10.0]],
        [[10.0, 10.0], [10.0, 10.0], [10.0, 10.0]],
        [[100.0, 10.0], [120.0, 10.0], [100.0, 30.0]],
    ];
    let bins = grid.bin_triangles(&tris).unwrap();
    assert!(bins.iter().all(Vec::is_empty));
    assert_eq!(grid.bin_triangles(&[]).unwrap().len(), 16);
}

#[test]
fn error_display_is_descriptive() {
    let errors = [
        MortonError::CoordOutOfRange,
        MortonError::ZeroDimension,
        MortonError::ZeroTile,
        MortonError::NonFinite,
        MortonError::InvertedBox,
    ];
    let mut messages: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
    assert!(messages.iter().all(|m| !m.is_empty()));
    messages.sort();
    messages.dedup();
    assert_eq!(messages.len(), errors.len());
    let _: &dyn std::error::Error = &MortonError::NonFinite;
}
