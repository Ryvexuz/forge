use gis_core::{
    Aabb, Crs, DemGrid, LonLat, OsmDataset, Quadtree, SpatialPoint, brute_force_nearest,
    brute_force_rect, lonlat_to_tile, reproject_point, tile_bounds_wgs84, utm_to_wgs84,
    vincenty_distance_m, web_mercator_to_wgs84, wgs84_to_utm, wgs84_to_web_mercator,
};

#[test]
fn projections_and_vincenty_geodesic_accurate() {
    let nyc = LonLat::new(-74.0060, 40.7128);
    let london = LonLat::new(-0.1276, 51.5072);

    // Web Mercator round-trip
    let merc = wgs84_to_web_mercator(nyc);
    let back_merc = web_mercator_to_wgs84(merc);
    assert!((back_merc.lon_deg - nyc.lon_deg).abs() < 1e-10);
    assert!((back_merc.lat_deg - nyc.lat_deg).abs() < 1e-10);

    // UTM round-trip across northern and southern hemispheres
    for sample in [nyc, london, LonLat::new(151.2093, -33.8688)] {
        let utm = wgs84_to_utm(sample);
        let back = utm_to_wgs84(utm);
        assert!(
            (back.lon_deg - sample.lon_deg).abs() < 1e-8
                && (back.lat_deg - sample.lat_deg).abs() < 1e-8,
            "utm roundtrip drift for {sample:?} -> {back:?}"
        );
    }

    // Reproject dispatcher
    let (ux, uy) = reproject_point(
        nyc.lon_deg,
        nyc.lat_deg,
        Crs::Wgs84,
        Crs::Utm {
            zone: 18,
            northern: true,
        },
    );
    let (lon_rt, lat_rt) = reproject_point(
        ux,
        uy,
        Crs::Utm {
            zone: 18,
            northern: true,
        },
        Crs::Wgs84,
    );
    assert!((lon_rt - nyc.lon_deg).abs() < 1e-8 && (lat_rt - nyc.lat_deg).abs() < 1e-8);

    // Vincenty inverse distance NYC <-> London (~5585.2 km on WGS84)
    let d_nyc_lon = vincenty_distance_m(nyc, london);
    assert!(
        (d_nyc_lon - 5_585_233.0).abs() < 1_000.0,
        "unexpected NYC-London distance {d_nyc_lon}"
    );
    assert!(vincenty_distance_m(nyc, nyc) == 0.0);

    // 1 degree along equator on WGS84 = pi/180 * 6378137 ~= 111319.491 m
    let eq = vincenty_distance_m(LonLat::new(0.0, 0.0), LonLat::new(1.0, 0.0));
    assert!((eq - 111_319.490_79).abs() < 0.01, "eq 1deg = {eq}");
}

#[test]
fn dem_ascii_grid_bilinear_and_slope_exact_on_plane() {
    // Planar ramp z(x, y) = 100.0 + 0.1 * x + 0.2 * y over cell centers.
    let cell = 10.0;
    let xll = 1000.0;
    let yll = 2000.0;
    let ncols = 5;
    let nrows = 5;
    let mut rows = Vec::new();
    for r in 0..nrows {
        let cy = yll + (nrows - 1 - r) as f64 * cell + 0.5 * cell;
        let mut cols = Vec::new();
        for c in 0..ncols {
            let cx = xll + c as f64 * cell + 0.5 * cell;
            let z = 100.0 + 0.1 * (cx - xll) + 0.2 * (cy - yll);
            cols.push(format!("{z:.6}"));
        }
        rows.push(cols.join(" "));
    }
    let asc = format!(
        "ncols {ncols}\nnrows {nrows}\nxllcorner {xll}\nyllcorner {yll}\ncellsize {cell}\nNODATA_value -9999\n{}",
        rows.join("\n")
    );

    let dem = DemGrid::from_ascii_grid(&asc).expect("parse ascii dem");
    let px = xll + 23.4;
    let py = yll + 27.6;
    let z = dem.sample_bilinear(px, py).expect("inside bounds");
    let expected = 100.0 + 0.1 * 23.4 + 0.2 * 27.6;
    assert!((z - expected).abs() < 1e-4, "z={z} expected={expected}");

    let (slope, _aspect) = dem.slope_aspect_rad(px, py).expect("slope");
    let expected_slope = (0.1_f64 * 0.1 + 0.2 * 0.2).sqrt().atan();
    assert!(
        (slope - expected_slope).abs() < 1e-4,
        "slope={slope} expected={expected_slope}"
    );
}

#[test]
fn osm_xml_loads_ways_and_geodesic_length() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<osm version="0.6">
  <node id="1" lat="0.0" lon="0.0">
    <tag k="name" v="Origin"/>
  </node>
  <node id="2" lat="0.0" lon="0.01"/>
  <node id="3" lat="0.01" lon="0.01"/>
  <way id="100">
    <nd ref="1"/>
    <nd ref="2"/>
    <nd ref="3"/>
    <tag k="highway" v="residential"/>
  </way>
</osm>"#;
    let ds = OsmDataset::from_xml(xml).expect("parse osm xml");
    assert_eq!(ds.nodes.len(), 3);
    assert_eq!(ds.ways.len(), 1);
    assert_eq!(ds.node(1).unwrap().tags.get("name").map(String::as_str), Some("Origin"));

    let len_m = ds.way_length_m(100).expect("way length");
    let d12 = vincenty_distance_m(LonLat::new(0.0, 0.0), LonLat::new(0.01, 0.0));
    let d23 = vincenty_distance_m(LonLat::new(0.01, 0.0), LonLat::new(0.01, 0.01));
    assert!((len_m - (d12 + d23)).abs() < 1e-6);
}

#[test]
fn slippy_tile_roundtrip_contains_source_point() {
    let pt = LonLat::new(13.404954, 52.520008);
    for z in [4_u8, 10, 15] {
        let tile = lonlat_to_tile(pt, z);
        let (sw, ne) = tile_bounds_wgs84(tile);
        assert!(
            pt.lon_deg >= sw.lon_deg && pt.lon_deg <= ne.lon_deg,
            "lon out of tile at z={z}"
        );
        assert!(
            pt.lat_deg >= sw.lat_deg && pt.lat_deg <= ne.lat_deg,
            "lat out of tile at z={z}"
        );
    }
}

#[test]
fn quadtree_matches_bruteforce_rect_and_nearest() {
    let mut seed: u64 = 0x5EED_1234_ABCD_9876;
    let mut next_f = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((seed >> 32) as f64) / (u32::MAX as f64)
    };

    let bounds = Aabb::new(0.0, 0.0, 1000.0, 1000.0);
    let mut qt = Quadtree::new(bounds, 4, 12);
    let mut pts = Vec::with_capacity(500);
    for id in 0..500_u64 {
        let p = SpatialPoint {
            id,
            x: next_f() * 1000.0,
            y: next_f() * 1000.0,
        };
        assert!(qt.insert(p));
        pts.push(p);
    }

    for _ in 0..20 {
        let x0 = next_f() * 800.0;
        let y0 = next_f() * 800.0;
        let rect = Aabb::new(x0, y0, x0 + 200.0, y0 + 200.0);
        let mut got = Vec::new();
        qt.query_rect(&rect, &mut got);
        got.sort_unstable();
        let expected = brute_force_rect(&pts, &rect);
        assert_eq!(got, expected);

        let qx = next_f() * 1000.0;
        let qy = next_f() * 1000.0;
        let nn_qt = qt.nearest(qx, qy).unwrap();
        let nn_bf = brute_force_nearest(&pts, qx, qy).unwrap();
        assert_eq!(nn_qt.0, nn_bf.0);
        assert!((nn_qt.1 - nn_bf.1).abs() < 1e-9);
    }
}

#[test]
fn dem_ascii_grid_round_trip_preserves_elevations() {
    let dem = DemGrid {
        ncols: 3,
        nrows: 2,
        xllcorner: 100.0,
        yllcorner: 200.0,
        cellsize: 10.0,
        nodata: -9999.0,
        data: vec![10.5, 20.0, 30.25, 15.0, 25.5, 40.0],
    };
    let text = dem.to_ascii_grid();
    let parsed = DemGrid::from_ascii_grid(&text).expect("re-parse ASCII DEM");
    assert_eq!(parsed.ncols, dem.ncols);
    assert_eq!(parsed.nrows, dem.nrows);
    for (a, b) in parsed.data.iter().zip(dem.data.iter()) {
        assert!((a - b).abs() < 1e-3);
    }
}
