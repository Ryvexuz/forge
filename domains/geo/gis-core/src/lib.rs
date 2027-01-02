//! Broadsword GIS core (`groups/geo/gis-core`, Node 3.24).

pub mod facade;
pub mod gdal_native;
pub mod geohash;
pub mod great_circle;
pub mod osm;
pub mod overlay;
pub mod planar_polygon;
pub mod polyline_codec;
pub mod proj;
pub mod proj_native;
pub mod raster;
pub mod rhumb_line;
pub mod simplify;
pub mod spatial;
pub mod terrain;
pub mod tile_cache;
pub mod utm_zone;

pub use facade::{
    BandCalibration, CalibratedGeoRaster, CrsInfo, CrsTransform, GeoBounds, GeoFeature,
    GeoGeometry, GeoLayer, GeoPolygonRings, GeoRaster, GeoRing, GeoVector, GisError, WayProfile,
    WayProfileSample,
};
pub use facade::{PixelWindow, RasterTile, StreamingRasterStats, TiledGeoRaster};

pub use osm::{OsmDataset, OsmNode, OsmWay};
pub use overlay::{
    BooleanOp, BufferOptions, CapStyle, Coord as OverlayCoord, JoinStyle, LinearRing, MultiPolygon,
    OverlayError, Polygon as OverlayPolygon, Validity, area as overlay_area, buffer, contains,
    difference, disjoint, intersection, intersects, is_valid, make_valid, overlaps,
    overlay as overlay_boolean, symmetric_difference, touches, union, within,
};
pub use proj::{
    Crs, LonLat, MercatorPoint, TileCoord, UtmCoord, haversine_distance_m, lonlat_to_tile,
    reproject_point, tile_bounds_wgs84, utm_to_wgs84, utm_zone_for_lon, vincenty_distance_m,
    web_mercator_to_wgs84, wgs84_to_utm, wgs84_to_utm_in_zone, wgs84_to_web_mercator,
};
pub use raster::DemGrid;
pub use simplify::{
    SimplifyError, douglas_peucker, simplify_ring, visvalingam_to_count, visvalingam_whyatt,
};
pub use spatial::{Aabb, Quadtree, SpatialPoint, brute_force_nearest, brute_force_rect};
pub use terrain::{HillshadeParams, LineOfSightResult, compute_hillshade, line_of_sight};
pub use tile_cache::{
    MAX_SLIPPY_ZOOM, TileByteSize, TileCache, TileCacheConfig, TileCacheError, TileCacheStats,
    TileKey, tile_bounds_intersect, tile_children, tile_parent, tiles_covering_wgs84,
    validate_tile_coord,
};
