# GIS Core Test Data Provenance (`domains/geo/gis-core/test_data`)

All files in this directory are **first-party synthetic analytical GIS fixtures** created specifically for Broadsword Forge (`Node 3.24` / `GAP-12`) to exercise real GDAL/OGR raster and vector I/O and real PROJ coordinate transformations without introducing third-party copyrighted datasets or large binary blobs.

## License & IP Status

- **Author / Origin:** Broadsword Forge first-party analytical generator (using staged GDAL 3.13.3 `gdal_translate` / `ogr2ogr` and PROJ 9.9.0 `cs2cs`).
- **Third-Party Data:** None. Place names and the Paradise Valley / Mount Rainier coordinate frame (`EPSG:32610` / `EPSG:4326`) are used solely as an illustrative alpine reference frame; all elevations and feature geometries are first-party analytical surfaces and polylines.
- **License:** Governed by the Broadsword Forge repository license (no separate third-party attribution or copyleft obligations).

## Files

| File | Format / Driver | CRS | Extent / Size | SHA-256 |
| --- | --- | --- | --- | --- |
| `mt_rainier_patch_utm10n.tif` | GeoTIFF (`GTiff`, Float32, DEFLATE+PREDICTOR=3, `NODATA=-9999`) | `EPSG:32610` (WGS 84 / UTM zone 10N) | `65×65` @ `30 m` (`[595600, 5181050]`..`[597550, 5183000]`), elevation `1317.307..2133.427 m`, 10,611 B | `e40b509d9e279fb9001d572b0bf8f1145a0609dd3aa3e62bde3b88ff1cf4365e` |
| `mt_rainier_patch_features.geojson` | RFC 7946 GeoJSON (`GeoJSON`) | `EPSG:4326` (WGS 84 lon/lat) | 9 features (3 `highway` LineStrings, 2 `waterway` LineStrings, 2 Polygons `building`/`natural`, 2 Points `natural=peak`/`waterway=waterfall`), 5,339 B | `1a62e34bbaec857421c97a88cdac5d2a0714514e0674a71f2983f02623be480e` |
| `mt_rainier_patch_features.gpkg` | OGC GeoPackage (`GPKG`) | `EPSG:4326` (WGS 84 lon/lat) | 3 layers (`roads`, `waterways`, `landmarks`), 9 features matching GeoJSON, 147,456 B | `d4000b97d26004791001133d6135e3e66a96b3291e91b921cfc1e6250ef668bc` |
| `mt_rainier_patch_features.osm` | OpenStreetMap 0.6 XML (`OSM` / `gis_core::OsmDataset`) | `EPSG:4326` (WGS 84 lon/lat) | Matching nodes, ways, closed building/meadow polygons, and tags, 4,547 B | `434e0fd3dd2bcef4435d1f1009c4222faa7885133864413a821349f431b7b04c` |

## Cross-CRS Alignment

The GeoTIFF DEM is stored in projected meters (`EPSG:32610`), while the GeoJSON, GeoPackage, and OSM vector fixtures are stored in geographic WGS 84 degrees (`EPSG:4326`) with every vertex lying strictly inside the DEM footprint. Consuming them together via `gis_core::facade` (`GeoRaster`, `GeoVector::open_reprojected`, `CrsTransform`) exercises genuine PROJ coordinate transformation and GDAL/OGR decoding end-to-end.
