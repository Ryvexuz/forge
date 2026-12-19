use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::mem::size_of;

use gis_core::{
    DemGrid, LonLat, MAX_SLIPPY_ZOOM, TileByteSize, TileCache, TileCacheConfig, TileCacheError,
    TileCacheStats, TileCoord, TileKey, lonlat_to_tile, tile_bounds_intersect, tile_children,
    tile_parent, tiles_covering_wgs84, validate_tile_coord,
};

fn key(layer_id: u32, z: u8, x: u32, y: u32) -> TileKey {
    TileKey {
        layer_id,
        coord: TileCoord { z, x, y },
    }
}

fn sample_dem(ncols: usize, nrows: usize) -> DemGrid {
    DemGrid {
        ncols,
        nrows,
        xllcorner: 0.0,
        yllcorner: 0.0,
        cellsize: 1.0,
        nodata: -9999.0,
        data: vec![42.0; ncols * nrows],
    }
}

#[test]
fn validate_tile_coord_bounds_and_max_zoom() {
    assert_eq!(MAX_SLIPPY_ZOOM, 30);

    // Zoom 0 accepts only (0, 0).
    assert_eq!(validate_tile_coord(TileCoord { z: 0, x: 0, y: 0 }), Ok(()));
    assert_eq!(
        validate_tile_coord(TileCoord { z: 0, x: 1, y: 0 }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 0,
            x: 1,
            y: 0
        }))
    );
    assert_eq!(
        validate_tile_coord(TileCoord { z: 0, x: 0, y: 1 }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 0,
            x: 0,
            y: 1
        }))
    );

    // Intermediate zoom boundaries.
    let max_z5 = (1_u32 << 5) - 1;
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: 5,
            x: max_z5,
            y: max_z5
        }),
        Ok(())
    );
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: 5,
            x: max_z5 + 1,
            y: 0
        }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 5,
            x: max_z5 + 1,
            y: 0
        }))
    );
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: 5,
            x: 0,
            y: max_z5 + 1
        }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 5,
            x: 0,
            y: max_z5 + 1
        }))
    );

    // Max zoom boundaries (no shift overflow).
    let max_xy = (1_u32 << MAX_SLIPPY_ZOOM) - 1;
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: 0,
            y: 0
        }),
        Ok(())
    );
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: max_xy,
            y: max_xy
        }),
        Ok(())
    );
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: max_xy + 1,
            y: max_xy
        }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: max_xy + 1,
            y: max_xy
        }))
    );
    assert_eq!(
        validate_tile_coord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: 0,
            y: max_xy + 1
        }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: MAX_SLIPPY_ZOOM,
            x: 0,
            y: max_xy + 1
        }))
    );

    // Invalid zooms.
    for z in [MAX_SLIPPY_ZOOM + 1, 31, 32, 64, u8::MAX] {
        assert_eq!(
            validate_tile_coord(TileCoord { z, x: 0, y: 0 }),
            Err(TileCacheError::InvalidZoom { zoom: z })
        );
    }
}

#[test]
fn parent_and_children_round_trip_and_zoom_limits() {
    // Zoom 0 has no parent and splits into the 4 zoom-1 tiles in row-major [NW, NE, SW, SE].
    let root = TileCoord { z: 0, x: 0, y: 0 };
    assert_eq!(tile_parent(root), Ok(None));
    let root_children = tile_children(root).expect("zoom 0 children");
    assert_eq!(
        root_children,
        [
            TileCoord { z: 1, x: 0, y: 0 }, // NW
            TileCoord { z: 1, x: 1, y: 0 }, // NE
            TileCoord { z: 1, x: 0, y: 1 }, // SW
            TileCoord { z: 1, x: 1, y: 1 }, // SE
        ]
    );
    for child in root_children {
        assert_eq!(tile_parent(child), Ok(Some(root)));
    }

    // Arbitrary tile round-trip.
    let tile = TileCoord {
        z: 12,
        x: 2145,
        y: 1347,
    };
    let children = tile_children(tile).expect("z=12 children");
    assert_eq!(
        children,
        [
            TileCoord {
                z: 13,
                x: 4290,
                y: 2694
            },
            TileCoord {
                z: 13,
                x: 4291,
                y: 2694
            },
            TileCoord {
                z: 13,
                x: 4290,
                y: 2695
            },
            TileCoord {
                z: 13,
                x: 4291,
                y: 2695
            },
        ]
    );
    for child in children {
        assert_eq!(tile_parent(child), Ok(Some(tile)));
    }

    // MAX_SLIPPY_ZOOM - 1 can still subdivide cleanly; MAX_SLIPPY_ZOOM cannot.
    let penult_max = (1_u32 << (MAX_SLIPPY_ZOOM - 1)) - 1;
    let penult = TileCoord {
        z: MAX_SLIPPY_ZOOM - 1,
        x: penult_max,
        y: penult_max,
    };
    let max_xy = (1_u32 << MAX_SLIPPY_ZOOM) - 1;
    let leaves = tile_children(penult).expect("z=29 children");
    assert_eq!(
        leaves,
        [
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: max_xy - 1,
                y: max_xy - 1
            },
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: max_xy,
                y: max_xy - 1
            },
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: max_xy - 1,
                y: max_xy
            },
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: max_xy,
                y: max_xy
            },
        ]
    );
    for leaf in leaves {
        assert_eq!(tile_parent(leaf), Ok(Some(penult)));
        assert_eq!(
            tile_children(leaf),
            Err(TileCacheError::InvalidZoom {
                zoom: MAX_SLIPPY_ZOOM
            })
        );
    }

    // Invalid coords error properly.
    assert_eq!(
        tile_parent(TileCoord {
            z: 2,
            x: 4,
            y: 0
        }),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 2,
            x: 4,
            y: 0
        }))
    );
    assert_eq!(
        tile_children(TileCoord {
            z: MAX_SLIPPY_ZOOM + 1,
            x: 0,
            y: 0
        }),
        Err(TileCacheError::InvalidZoom {
            zoom: MAX_SLIPPY_ZOOM + 1
        })
    );
}

#[test]
fn tiles_covering_wgs84_standard_antimeridian_and_cap() {
    // Zoom 0 covers everything with the single root tile.
    let z0 = tiles_covering_wgs84(
        LonLat::new(-180.0, -90.0),
        LonLat::new(180.0, 90.0),
        0,
        1,
    )
    .expect("zoom 0 world");
    assert_eq!(z0, vec![TileCoord { z: 0, x: 0, y: 0 }]);

    // Standard box across multiple rows and columns at zoom 2 (4x4 grid).
    let sw = LonLat::new(-100.0, -10.0);
    let ne = LonLat::new(10.0, 40.0);
    let nw_tile = lonlat_to_tile(LonLat::new(sw.lon_deg, ne.lat_deg), 2);
    let se_tile = lonlat_to_tile(LonLat::new(ne.lon_deg, sw.lat_deg), 2);
    assert!(nw_tile.y <= se_tile.y, "Mercator y increases southward");
    assert!(nw_tile.x <= se_tile.x);

    let mut expected_std = Vec::new();
    for y in nw_tile.y..=se_tile.y {
        for x in nw_tile.x..=se_tile.x {
            expected_std.push(TileCoord { z: 2, x, y });
        }
    }
    let got_std = tiles_covering_wgs84(sw, ne, 2, expected_std.len()).expect("standard bbox");
    assert_eq!(got_std, expected_std);

    // Exact row-major ordering and deduplication check.
    let unique_std: HashSet<_> = got_std.iter().copied().collect();
    assert_eq!(unique_std.len(), got_std.len());
    for pair in got_std.windows(2) {
        assert!((pair[0].y, pair[0].x) < (pair[1].y, pair[1].x));
    }

    // Standard cap enforcement (one fewer than needed must fail).
    assert!(matches!(
        tiles_covering_wgs84(sw, ne, 2, expected_std.len() - 1),
        Err(TileCacheError::InvalidBounds(_))
    ));

    // Single-point bbox returns exactly 1 tile.
    let pt = LonLat::new(13.404954, 52.520008);
    let single = tiles_covering_wgs84(pt, pt, 10, 1).expect("single point");
    assert_eq!(single, vec![lonlat_to_tile(pt, 10)]);

    // Poles are clamped cleanly within valid Web Mercator range.
    let poles = tiles_covering_wgs84(
        LonLat::new(-180.0, -90.0),
        LonLat::new(180.0, 90.0),
        1,
        4,
    )
    .expect("poles zoom 1");
    assert_eq!(
        poles,
        vec![
            TileCoord { z: 1, x: 0, y: 0 },
            TileCoord { z: 1, x: 1, y: 0 },
            TileCoord { z: 1, x: 0, y: 1 },
            TileCoord { z: 1, x: 1, y: 1 },
        ]
    );

    // Antimeridian wrap (sw.lon > ne.lon): east Pacific side + west Pacific side at zoom 2.
    let wrap_sw = LonLat::new(150.0, 10.0); // x = 3 at z=2
    let wrap_ne = LonLat::new(-150.0, 20.0); // x = 0 at z=2
    let wrap = tiles_covering_wgs84(wrap_sw, wrap_ne, 2, 16).expect("antimeridian wrap");
    let wrap_y_north = lonlat_to_tile(LonLat::new(0.0, wrap_ne.lat_deg), 2).y;
    let wrap_y_south = lonlat_to_tile(LonLat::new(0.0, wrap_sw.lat_deg), 2).y;
    let mut expected_wrap = Vec::new();
    for y in wrap_y_north..=wrap_y_south {
        expected_wrap.push(TileCoord { z: 2, x: 0, y });
        expected_wrap.push(TileCoord { z: 2, x: 3, y });
    }
    assert_eq!(wrap, expected_wrap);
    let wrap_unique: HashSet<_> = wrap.iter().copied().collect();
    assert_eq!(wrap_unique.len(), wrap.len());
    for pair in wrap.windows(2) {
        assert!((pair[0].y, pair[0].x) < (pair[1].y, pair[1].x));
    }

    // Touching/overlapping antimeridian wrap deduplicates to full row [0..=2^z-1].
    let overlap_sw = LonLat::new(10.0, 0.0); // x = 2 at z=2
    let overlap_ne = LonLat::new(5.0, 0.0); // x = 2 at z=2 -> overlaps x=2
    let overlap = tiles_covering_wgs84(overlap_sw, overlap_ne, 2, 4).expect("overlap wrap");
    let eq_y = lonlat_to_tile(LonLat::new(0.0, 0.0), 2).y;
    assert_eq!(
        overlap,
        vec![
            TileCoord { z: 2, x: 0, y: eq_y },
            TileCoord { z: 2, x: 1, y: eq_y },
            TileCoord { z: 2, x: 2, y: eq_y },
            TileCoord { z: 2, x: 3, y: eq_y },
        ]
    );
    assert!(matches!(
        tiles_covering_wgs84(overlap_sw, overlap_ne, 2, 3),
        Err(TileCacheError::InvalidBounds(_))
    ));

    // max_tiles == 0 always errors before allocating.
    assert!(matches!(
        tiles_covering_wgs84(pt, pt, 0, 0),
        Err(TileCacheError::InvalidBounds(_))
    ));

    // High-zoom world bbox must reject immediately via overflow-safe pre-allocation check.
    assert!(matches!(
        tiles_covering_wgs84(
            LonLat::new(-180.0, -85.0),
            LonLat::new(180.0, 85.0),
            MAX_SLIPPY_ZOOM,
            1_000_000,
        ),
        Err(TileCacheError::InvalidBounds(_))
    ));

    // Invalid zoom.
    assert_eq!(
        tiles_covering_wgs84(pt, pt, MAX_SLIPPY_ZOOM + 1, 16),
        Err(TileCacheError::InvalidZoom {
            zoom: MAX_SLIPPY_ZOOM + 1
        })
    );

    // Non-finite, out-of-range, and inverted-latitude bounds.
    let invalid_cases = [
        (LonLat::new(f64::NAN, 0.0), LonLat::new(1.0, 1.0)),
        (LonLat::new(0.0, f64::INFINITY), LonLat::new(1.0, 1.0)),
        (LonLat::new(0.0, 0.0), LonLat::new(f64::NEG_INFINITY, 1.0)),
        (LonLat::new(0.0, 0.0), LonLat::new(1.0, f64::NAN)),
        (LonLat::new(-181.0, 0.0), LonLat::new(0.0, 1.0)),
        (LonLat::new(0.0, 0.0), LonLat::new(181.0, 1.0)),
        (LonLat::new(0.0, -91.0), LonLat::new(1.0, 0.0)),
        (LonLat::new(0.0, 0.0), LonLat::new(1.0, 91.0)),
        (LonLat::new(0.0, 10.0), LonLat::new(1.0, 9.0)), // sw.lat > ne.lat
    ];
    for (bad_sw, bad_ne) in invalid_cases {
        assert!(
            matches!(
                tiles_covering_wgs84(bad_sw, bad_ne, 2, 16),
                Err(TileCacheError::InvalidBounds(_))
            ),
            "expected InvalidBounds for sw={bad_sw:?}, ne={bad_ne:?}"
        );
    }
}

#[test]
fn tile_bounds_intersect_exact_same_and_cross_zoom() {
    let a = TileCoord { z: 3, x: 4, y: 2 };
    // Identical tile intersects itself.
    assert_eq!(tile_bounds_intersect(a, a), Ok(true));

    // Adjacent tiles sharing an edge or corner do NOT intersect (half-open intervals).
    assert_eq!(
        tile_bounds_intersect(a, TileCoord { z: 3, x: 5, y: 2 }),
        Ok(false)
    );
    assert_eq!(
        tile_bounds_intersect(a, TileCoord { z: 3, x: 3, y: 2 }),
        Ok(false)
    );
    assert_eq!(
        tile_bounds_intersect(a, TileCoord { z: 3, x: 4, y: 3 }),
        Ok(false)
    );
    assert_eq!(
        tile_bounds_intersect(a, TileCoord { z: 3, x: 4, y: 1 }),
        Ok(false)
    );
    assert_eq!(
        tile_bounds_intersect(a, TileCoord { z: 3, x: 5, y: 3 }),
        Ok(false)
    );

    // Parent and all children intersect; symmetric in argument order.
    let parent = tile_parent(a).unwrap().unwrap();
    assert_eq!(tile_bounds_intersect(parent, a), Ok(true));
    assert_eq!(tile_bounds_intersect(a, parent), Ok(true));

    for child in tile_children(a).unwrap() {
        assert_eq!(tile_bounds_intersect(a, child), Ok(true));
        assert_eq!(tile_bounds_intersect(child, a), Ok(true));
        assert_eq!(tile_bounds_intersect(parent, child), Ok(true));
    }

    // Sibling of parent shares an edge with `a`'s grandparent boundary -> must NOT intersect.
    let parent_east = TileCoord {
        z: parent.z,
        x: parent.x + 1,
        y: parent.y,
    };
    assert_eq!(tile_bounds_intersect(a, parent_east), Ok(false));
    let west_child_of_east_parent = tile_children(parent_east).unwrap()[0];
    assert_eq!(tile_bounds_intersect(a, west_child_of_east_parent), Ok(false));

    // Zoom 0 vs MAX_SLIPPY_ZOOM extremes.
    let root = TileCoord { z: 0, x: 0, y: 0 };
    let max_xy = (1_u32 << MAX_SLIPPY_ZOOM) - 1;
    let leaf_nw = TileCoord {
        z: MAX_SLIPPY_ZOOM,
        x: 0,
        y: 0,
    };
    let leaf_se = TileCoord {
        z: MAX_SLIPPY_ZOOM,
        x: max_xy,
        y: max_xy,
    };
    assert_eq!(tile_bounds_intersect(root, leaf_nw), Ok(true));
    assert_eq!(tile_bounds_intersect(leaf_se, root), Ok(true));

    // Zoom 1 quadrant vs exact adjacent MAX_SLIPPY_ZOOM leaf across the prime meridian / equator.
    let mid = 1_u32 << (MAX_SLIPPY_ZOOM - 1);
    let q_nw = TileCoord { z: 1, x: 0, y: 0 };
    assert_eq!(
        tile_bounds_intersect(
            q_nw,
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: mid - 1,
                y: mid - 1
            }
        ),
        Ok(true)
    );
    assert_eq!(
        tile_bounds_intersect(
            q_nw,
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: mid,
                y: mid - 1
            }
        ),
        Ok(false)
    );
    assert_eq!(
        tile_bounds_intersect(
            q_nw,
            TileCoord {
                z: MAX_SLIPPY_ZOOM,
                x: mid - 1,
                y: mid
            }
        ),
        Ok(false)
    );

    // Invalid coords error.
    assert_eq!(
        tile_bounds_intersect(
            TileCoord {
                z: 1,
                x: 2,
                y: 0
            },
            root
        ),
        Err(TileCacheError::OutOfRangeCoord(TileCoord {
            z: 1,
            x: 2,
            y: 0
        }))
    );
    assert_eq!(
        tile_bounds_intersect(
            root,
            TileCoord {
                z: MAX_SLIPPY_ZOOM + 1,
                x: 0,
                y: 0
            }
        ),
        Err(TileCacheError::InvalidZoom {
            zoom: MAX_SLIPPY_ZOOM + 1
        })
    );
}

#[test]
fn lru_evicts_least_recently_used_by_entry_and_byte_budget() {
    // Part 1: Entry-budget eviction with `get` touching LRU and `peek` NOT touching LRU.
    let mut cache = TileCache::new(TileCacheConfig {
        max_bytes: 1024,
        max_entries: 3,
    })
    .expect("valid cache");

    let k1 = key(1, 2, 0, 0);
    let k2 = key(1, 2, 1, 0);
    let k3 = key(1, 2, 2, 0);
    let k4 = key(1, 2, 3, 0);
    let k5 = key(1, 2, 0, 1);

    assert!(cache.insert_with_size(k1, "t1", 10).unwrap().is_empty());
    assert!(cache.insert_with_size(k2, "t2", 10).unwrap().is_empty());
    assert!(cache.insert_with_size(k3, "t3", 10).unwrap().is_empty());
    assert_eq!(cache.lru_order_keys(), vec![k3, k2, k1]);

    // `peek` does NOT touch LRU order or hit/miss counters.
    assert_eq!(cache.peek(&k1), Some(&"t1"));
    assert_eq!(cache.lru_order_keys(), vec![k3, k2, k1]);
    assert_eq!(cache.stats().hits, 0);
    assert_eq!(cache.stats().misses, 0);

    // `get` promotes k1 to MRU and increments hits.
    assert_eq!(cache.get(&k1), Some(&"t1"));
    assert_eq!(cache.lru_order_keys(), vec![k1, k3, k2]);
    assert_eq!(cache.stats().hits, 1);

    // Inserting k4 evicts k2 (LRU).
    let evicted = cache.insert_with_size(k4, "t4", 10).unwrap();
    assert_eq!(evicted, vec![(k2, "t2")]);
    assert_eq!(cache.lru_order_keys(), vec![k4, k1, k3]);
    assert_eq!(cache.stats().entries, 3);
    assert_eq!(cache.stats().used_bytes, 30);
    assert_eq!(cache.stats().evictions, 1);

    // Part 2: Byte-budget eviction removes multiple victims in LRU-first order.
    let evicted_multi = cache.insert_with_size(k5, "t5", 1010).unwrap();
    assert_eq!(evicted_multi, vec![(k3, "t3"), (k1, "t1")]);
    assert_eq!(cache.lru_order_keys(), vec![k5, k4]);
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().used_bytes, 1020);
    assert_eq!(cache.stats().evictions, 3);

    // Byte-budget eviction when max_entries has plenty of room.
    let mut byte_cache = TileCache::new(TileCacheConfig {
        max_bytes: 100,
        max_entries: 16,
    })
    .unwrap();
    let a = key(0, 3, 0, 0);
    let b = key(0, 3, 1, 0);
    let c = key(0, 3, 2, 0);
    let d = key(0, 3, 3, 0);
    assert!(byte_cache.insert_with_size(a, 1_u32, 40).unwrap().is_empty());
    assert!(byte_cache.insert_with_size(b, 2_u32, 40).unwrap().is_empty());
    assert!(byte_cache.insert_with_size(c, 3_u32, 20).unwrap().is_empty());
    assert_eq!(byte_cache.get(&a), Some(&1));
    // Order MRU -> LRU: a, c, b. Need 50 bytes -> evicts b (40) then c (20).
    let ev = byte_cache.insert_with_size(d, 4_u32, 50).unwrap();
    assert_eq!(ev, vec![(b, 2), (c, 3)]);
    assert_eq!(byte_cache.stats().used_bytes, 90);
    assert_eq!(byte_cache.stats().entries, 2);
    assert_eq!(byte_cache.lru_order_keys(), vec![d, a]);
}

#[test]
fn pinned_tiles_resist_eviction_and_fail_atomically_when_all_pinned() {
    let mut cache = TileCache::new(TileCacheConfig {
        max_bytes: 100,
        max_entries: 3,
    })
    .unwrap();

    let k1 = key(1, 2, 0, 0);
    let k2 = key(1, 2, 1, 0);
    let k3 = key(1, 2, 2, 0);
    let k4 = key(1, 2, 3, 0);
    let k5 = key(1, 2, 0, 1);

    // Pin/unpin on missing keys returns false and does not affect pins_active.
    assert!(!cache.pin(&k1));
    assert!(!cache.unpin(&k1));
    assert_eq!(cache.stats().pins_active, 0);

    cache.insert_with_size(k1, "a", 30).unwrap();
    cache.insert_with_size(k2, "b", 30).unwrap();
    cache.insert_with_size(k3, "c", 30).unwrap();

    // Double-pin k1 (refcount 2) counts as 1 active pin.
    assert!(cache.pin(&k1));
    assert!(cache.pin(&k1));
    assert_eq!(cache.stats().pins_active, 1);

    // Unpinning an unpinned existing key returns false.
    assert!(!cache.unpin(&k2));

    // Insert k4: k1 is LRU but pinned, so k2 (oldest unpinned) is evicted.
    let ev = cache.insert_with_size(k4, "d", 30).unwrap();
    assert_eq!(ev, vec![(k2, "b")]);
    assert_eq!(cache.peek(&k1), Some(&"a"));
    assert_eq!(cache.stats().used_bytes, 90);
    assert_eq!(cache.stats().pins_active, 1);

    // First unpin of k1 decrements refcount 2 -> 1: k1 must STILL resist eviction.
    assert!(cache.unpin(&k1));
    assert_eq!(cache.stats().pins_active, 1);
    let ev2 = cache.insert_with_size(k5, "e", 30).unwrap();
    assert_eq!(ev2, vec![(k3, "c")]);
    assert_eq!(cache.peek(&k1), Some(&"a"));

    // Pin k4 and k5 so all 3 entries are pinned.
    assert!(cache.pin(&k4));
    assert!(cache.pin(&k5));
    assert_eq!(cache.stats().pins_active, 3);

    // Snapshot state before atomic failure on CachePinnedFull (entry limit).
    let before_stats = cache.stats();
    let before_order = cache.lru_order_keys();
    let k6 = key(1, 2, 1, 1);
    assert_eq!(
        cache.insert_with_size(k6, "f", 10),
        Err(TileCacheError::CachePinnedFull)
    );
    assert_eq!(cache.stats(), before_stats);
    assert_eq!(cache.lru_order_keys(), before_order);
    assert_eq!(cache.peek(&k6), None);
    assert_eq!(cache.peek(&k1), Some(&"a"));
    assert_eq!(cache.peek(&k4), Some(&"d"));
    assert_eq!(cache.peek(&k5), Some(&"e"));

    // Second unpin of k1 drops refcount 1 -> 0; extra unpin returns false (no underflow).
    assert!(cache.unpin(&k1));
    assert_eq!(cache.stats().pins_active, 2);
    assert!(!cache.unpin(&k1));
    assert_eq!(cache.stats().pins_active, 2);

    // Byte-budget CachePinnedFull when 10 free + 30 evictable (k1) = 40 < 41 bytes needed.
    let before_stats_byte = cache.stats();
    let before_order_byte = cache.lru_order_keys();
    assert_eq!(
        cache.insert_with_size(k6, "big", 41),
        Err(TileCacheError::CachePinnedFull)
    );
    assert_eq!(cache.stats(), before_stats_byte);
    assert_eq!(cache.lru_order_keys(), before_order_byte);
    assert_eq!(cache.peek(&k1), Some(&"a"));

    // Now inserting k6 with size 40 succeeds (10 free + 30 evicted from k1 = 40 available).
    let ev3 = cache.insert_with_size(k6, "fit", 40).unwrap();
    assert_eq!(ev3, vec![(k1, "a")]);
    assert_eq!(cache.stats().pins_active, 2);
    assert_eq!(cache.stats().used_bytes, 100);
}

#[test]
fn replace_existing_and_entry_too_large_preserve_invariants() {
    // Zero budgets fail with InvalidBudget.
    assert_eq!(
        TileCache::<Vec<u8>>::new(TileCacheConfig {
            max_bytes: 0,
            max_entries: 4
        })
        .err(),
        Some(TileCacheError::InvalidBudget {
            max_bytes: 0,
            max_entries: 4
        })
    );
    assert_eq!(
        TileCache::<Vec<u8>>::new(TileCacheConfig {
            max_bytes: 100,
            max_entries: 0
        })
        .err(),
        Some(TileCacheError::InvalidBudget {
            max_bytes: 100,
            max_entries: 0
        })
    );
    assert_eq!(
        TileCache::<Vec<u8>>::new(TileCacheConfig {
            max_bytes: 0,
            max_entries: 0
        })
        .err(),
        Some(TileCacheError::InvalidBudget {
            max_bytes: 0,
            max_entries: 0
        })
    );

    let mut cache = TileCache::new(TileCacheConfig {
        max_bytes: 100,
        max_entries: 2,
    })
    .unwrap();
    let k1 = key(1, 2, 0, 0);
    let k2 = key(1, 2, 1, 0);

    // Oversized insert on empty cache fails atomically.
    assert_eq!(
        cache.insert_with_size(k1, "too-big", 101),
        Err(TileCacheError::EntryTooLarge {
            bytes: 101,
            max_bytes: 100
        })
    );
    assert_eq!(cache.stats().entries, 0);
    assert_eq!(cache.stats().used_bytes, 0);
    assert_eq!(cache.stats().evictions, 0);

    // Populate cache to full capacity (entries=2, used_bytes=90).
    assert!(cache.insert_with_size(k1, "v1", 40).unwrap().is_empty());
    assert!(cache.insert_with_size(k2, "v2", 50).unwrap().is_empty());
    assert!(cache.pin(&k1));

    // Oversized insert of a new key on non-empty cache fails without mutating anything.
    let k3 = key(1, 2, 2, 0);
    let snap = cache.stats();
    let order = cache.lru_order_keys();
    assert_eq!(
        cache.insert_with_size(k3, "huge", 101),
        Err(TileCacheError::EntryTooLarge {
            bytes: 101,
            max_bytes: 100
        })
    );
    assert_eq!(cache.stats(), snap);
    assert_eq!(cache.lru_order_keys(), order);

    // Replacing existing key with oversized value preserves old entry & pin count.
    assert_eq!(
        cache.insert_with_size(k1, "v1-huge", 120),
        Err(TileCacheError::EntryTooLarge {
            bytes: 120,
            max_bytes: 100
        })
    );
    assert_eq!(cache.stats(), snap);
    assert_eq!(cache.lru_order_keys(), order);
    assert_eq!(cache.peek(&k1), Some(&"v1"));

    // Replacing existing key within budget updates value, size, and moves to MRU without evicting
    // itself, dropping its pin, or incrementing `evictions`.
    let ev_same = cache.insert_with_size(k1, "v1-new", 50).unwrap();
    assert!(ev_same.is_empty());
    assert_eq!(cache.peek(&k1), Some(&"v1-new"));
    assert_eq!(cache.peek(&k2), Some(&"v2"));
    assert_eq!(cache.lru_order_keys(), vec![k1, k2]);
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().used_bytes, 100);
    assert_eq!(cache.stats().pins_active, 1);
    assert_eq!(cache.stats().evictions, 0);

    // Growing existing key beyond remaining free bytes evicts unpinned k2, never self.
    let ev_grow = cache.insert_with_size(k1, "v1-bigger", 80).unwrap();
    assert_eq!(ev_grow, vec![(k2, "v2")]);
    assert_eq!(cache.peek(&k1), Some(&"v1-bigger"));
    assert_eq!(cache.stats().entries, 1);
    assert_eq!(cache.stats().used_bytes, 80);
    assert_eq!(cache.stats().pins_active, 1);
    assert_eq!(cache.stats().evictions, 1);

    // Replacing existing key when remaining capacity is entirely pinned fails atomically.
    cache.insert_with_size(k2, "v2-pinned", 20).unwrap();
    assert!(cache.pin(&k2));
    let snap2 = cache.stats();
    let order2 = cache.lru_order_keys();
    assert_eq!(
        cache.insert_with_size(k1, "v1-too-wide", 90),
        Err(TileCacheError::CachePinnedFull)
    );
    assert_eq!(cache.stats(), snap2);
    assert_eq!(cache.lru_order_keys(), order2);
    assert_eq!(cache.peek(&k1), Some(&"v1-bigger"));
    assert_eq!(cache.peek(&k2), Some(&"v2-pinned"));

    // Shrinking an existing key reduces used_bytes cleanly.
    assert!(cache.insert_with_size(k1, "v1-small", 10).unwrap().is_empty());
    assert_eq!(cache.stats().used_bytes, 30);
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().pins_active, 2);
}

#[test]
fn stats_hits_misses_evictions_and_layer_eviction() {
    // Byte-size trait checks for Vec<u8>, Box<[u8]>, and DemGrid.
    let v = vec![0_u8; 32];
    assert_eq!(v.byte_size(), 32);
    let b: Box<[u8]> = vec![1_u8; 48].into_boxed_slice();
    assert_eq!(b.byte_size(), 48);

    let dem_small = sample_dem(2, 2);
    let expected_dem_small = size_of::<DemGrid>() + dem_small.data.len() * size_of::<f64>();
    assert_eq!(dem_small.byte_size(), expected_dem_small);

    let mut dem_cache = TileCache::new(TileCacheConfig {
        max_bytes: expected_dem_small * 2,
        max_entries: 4,
    })
    .unwrap();
    let d1 = key(10, 4, 0, 0);
    let d2 = key(10, 4, 1, 0);
    let d3 = key(10, 4, 2, 0);
    assert!(dem_cache.insert(d1, dem_small.clone()).unwrap().is_empty());
    assert!(dem_cache.insert(d2, dem_small.clone()).unwrap().is_empty());
    assert_eq!(dem_cache.stats().used_bytes, expected_dem_small * 2);
    let dem_ev = dem_cache.insert(d3, dem_small.clone()).unwrap();
    assert_eq!(dem_ev.len(), 1);
    assert_eq!(dem_ev[0].0, d1);
    assert_eq!(dem_ev[0].1, dem_small);
    assert_eq!(dem_cache.stats().used_bytes, expected_dem_small * 2);
    assert_eq!(dem_cache.stats().evictions, 1);

    // Vec<u8> cache testing hits/misses, evict_layer, remove, clear, and lru_order_keys.
    let mut cache = TileCache::new(TileCacheConfig {
        max_bytes: 100,
        max_entries: 10,
    })
    .unwrap();
    let l1_a = key(1, 3, 0, 0);
    let l1_b = key(1, 3, 1, 0);
    let l1_p = key(1, 3, 2, 0);
    let l2_a = key(2, 3, 0, 0);

    cache.insert(l1_a, vec![1; 10]).unwrap();
    cache.insert(l2_a, vec![2; 20]).unwrap();
    cache.insert(l1_b, vec![3; 15]).unwrap();
    cache.insert(l1_p, vec![4; 25]).unwrap();
    assert!(cache.pin(&l1_p));

    // Hits and misses accounting (`peek` untouched).
    assert!(cache.get(&l1_a).is_some());
    assert!(cache.get(&key(9, 3, 0, 0)).is_none());
    assert!(cache.peek(&key(9, 3, 1, 0)).is_none());
    assert_eq!(
        cache.stats(),
        TileCacheStats {
            entries: 4,
            used_bytes: 70,
            max_entries: 10,
            max_bytes: 100,
            hits: 1,
            misses: 1,
            evictions: 0,
            pins_active: 1,
        }
    );
    // l1_a was touched by get -> MRU. Order: l1_a, l1_p, l1_b, l2_a.
    assert_eq!(cache.lru_order_keys(), vec![l1_a, l1_p, l1_b, l2_a]);

    // evict_layer(1) drops unpinned layer-1 entries in LRU-first order (l1_b, then l1_a),
    // keeps pinned l1_p and layer-2 entry l2_a.
    let layer_evicted = cache.evict_layer(1);
    let evicted_keys: Vec<_> = layer_evicted.iter().map(|(k, _)| *k).collect();
    assert_eq!(evicted_keys, vec![l1_b, l1_a]);
    assert_eq!(cache.lru_order_keys(), vec![l1_p, l2_a]);
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().used_bytes, 45);
    assert_eq!(cache.stats().evictions, 2);
    assert_eq!(cache.stats().pins_active, 1);

    // `remove` drops pinned entry cleanly without incrementing `evictions`.
    let removed = cache.remove(&l1_p).expect("remove pinned l1_p");
    assert_eq!(removed, vec![4; 25]);
    assert_eq!(cache.remove(&l1_p), None);
    assert_eq!(cache.stats().entries, 1);
    assert_eq!(cache.stats().used_bytes, 20);
    assert_eq!(cache.stats().pins_active, 0);
    assert_eq!(cache.stats().evictions, 2);

    // `clear` empties entries/used_bytes/pins_active while preserving cumulative counters.
    assert!(cache.pin(&l2_a));
    cache.clear();
    assert!(cache.lru_order_keys().is_empty());
    assert_eq!(
        cache.stats(),
        TileCacheStats {
            entries: 0,
            used_bytes: 0,
            max_entries: 10,
            max_bytes: 100,
            hits: 1,
            misses: 1,
            evictions: 2,
            pins_active: 0,
        }
    );
}

#[test]
fn tile_cache_error_display_eq_and_std_error() {
    let errors = [
        TileCacheError::InvalidZoom { zoom: 31 },
        TileCacheError::OutOfRangeCoord(TileCoord {
            z: 2,
            x: 4,
            y: 1,
        }),
        TileCacheError::InvalidBounds("bad latitude".into()),
        TileCacheError::InvalidBudget {
            max_bytes: 0,
            max_entries: 1,
        },
        TileCacheError::EntryTooLarge {
            bytes: 200,
            max_bytes: 100,
        },
        TileCacheError::CachePinnedFull,
    ];

    for err in &errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        assert_eq!(err.clone(), *err);
        let dyn_err: &dyn Error = err;
        assert_eq!(dyn_err.to_string(), msg);
    }

    assert_ne!(errors[0], errors[1]);
    assert!(errors[0].to_string().contains("31"));
    assert!(errors[4].to_string().contains("200"));
    assert!(errors[4].to_string().contains("100"));
}

#[test]
fn tile_key_ordering_and_invalid_coord_on_insert() {
    let keys = [
        key(1, 2, 0, 1),
        key(0, 3, 0, 0),
        key(0, 2, 1, 0),
        key(0, 2, 0, 1),
        key(0, 2, 0, 0),
    ];
    let mut map = BTreeMap::new();
    for (i, k) in keys.iter().copied().enumerate() {
        map.insert(k, i);
    }
    let ordered: Vec<_> = map.keys().copied().collect();
    assert_eq!(
        ordered,
        vec![
            key(0, 2, 0, 0),
            key(0, 2, 0, 1),
            key(0, 2, 1, 0),
            key(0, 3, 0, 0),
            key(1, 2, 0, 1),
        ]
    );

    // Invalid coords on insert/insert_with_size fail atomically with zero mutation.
    let mut cache = TileCache::new(TileCacheConfig {
        max_bytes: 100,
        max_entries: 4,
    })
    .unwrap();
    let valid = key(0, 1, 0, 0);
    cache.insert(valid, vec![7; 16]).unwrap();
    let snap = cache.stats();

    let bad_zoom = key(0, MAX_SLIPPY_ZOOM + 1, 0, 0);
    assert_eq!(
        cache.insert(bad_zoom, vec![1; 4]),
        Err(TileCacheError::InvalidZoom {
            zoom: MAX_SLIPPY_ZOOM + 1
        })
    );
    let bad_coord = key(0, 2, 4, 0);
    assert_eq!(
        cache.insert_with_size(bad_coord, vec![1; 4], 4),
        Err(TileCacheError::OutOfRangeCoord(bad_coord.coord))
    );
    assert_eq!(cache.stats(), snap);
    assert_eq!(cache.peek(&valid), Some(&vec![7; 16]));
}
