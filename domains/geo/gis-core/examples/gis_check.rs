use gis_core::{DemGrid, LonLat, OsmDataset, UtmCoord, vincenty_distance_m, wgs84_to_utm};

fn main() {
    let a = LonLat::new(-74.0060, 40.7128);
    let b = LonLat::new(-0.1276, 51.5072);
    let dist = vincenty_distance_m(a, b);
    let utm: UtmCoord = wgs84_to_utm(a);
    let asc = "ncols 2\nnrows 2\nxllcorner 0\nyllcorner 0\ncellsize 10\n10 20\n30 40\n";
    let dem = DemGrid::from_ascii_grid(asc).expect("valid dem");
    let elev = dem.sample_bilinear(10.0, 10.0).expect("center sample");
    let osm = OsmDataset::from_xml(
        r#"<osm><node id="1" lat="0.0" lon="0.0"/><node id="2" lat="0.0" lon="0.01"/><way id="9"><nd ref="1"/><nd ref="2"/></way></osm>"#,
    )
    .expect("valid osm");
    let way_m = osm.way_length_m(9).expect("way distance");
    println!(
        "gis_check: ok vincenty_m={:.1} utm_zone={}{} easting={:.1} dem_center={:.2} way_m={:.2}",
        dist,
        utm.zone,
        if utm.northern { "N" } else { "S" },
        utm.easting_m,
        elev,
        way_m
    );
}
