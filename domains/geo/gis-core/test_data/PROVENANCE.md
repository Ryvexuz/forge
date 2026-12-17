# GIS Core Test Data Provenance (`domains/geo/gis-core/test_data`)

All files in this directory are **first-party synthetic analytical GIS fixtures** created specifically for Broadsword Forge (`Node 3.24` / `GAP-12`) to exercise real GDAL/OGR raster and vector I/O and real PROJ coordinate transformations without introducing third-party copyrighted datasets or large binary blobs.

## License & IP Status

- **Author / Origin:** Broadsword Forge first-party analytical generator ([`generate_fixtures.py`](generate_fixtures.py), using staged GDAL 3.13.3 `gdal_translate` / `ogr2ogr` and PROJ 9.9.0 `cs2cs`).
- **Third-Party Data:** None. Place names and the Paradise Valley / Mount Rainier coordinate frame (`EPSG:32610` / `EPSG:4326`) are used solely as an illustrative alpine reference frame; all elevations and feature geometries are first-party analytical surfaces and polylines.
- **License:** Governed by the Broadsword Forge repository license (no separate third-party attribution or copyleft obligations).

## Reproducibility

Regenerate all four fixtures or verify byte-for-byte SHA-256 parity using the committed stdlib Python script and staged `proj-gdal-*` binaries:

```bash
python3 -B domains/geo/gis-core/test_data/generate_fixtures.py
python3 -B domains/geo/gis-core/test_data/generate_fixtures.py --check
```

## Files

| File | Format / Driver | CRS | Extent / Size | SHA-256 |
| --- | --- | --- | --- | --- |
| `mt_rainier_patch_utm10n.tif` | GeoTIFF (`GTiff`, Float32, DEFLATE+PREDICTOR=3, `NODATA=-9999`) | `EPSG:32610` (WGS 84 / UTM zone 10N) | `65×65` @ `30 m` (`[595600, 5181050]`..`[597550, 5183000]`), elevation `1329.079..2131.137 m`, 10,609 B | `798279fa66dcebc91b145384c1ce5f9626a9ed0e25cd2876043f425c2f84b253` |
| `mt_rainier_patch_features.geojson` | RFC 7946 GeoJSON (`GeoJSON`) | `EPSG:4326` (WGS 84 lon/lat) | 9 features (3 `highway` LineStrings, 2 `waterway` LineStrings, 2 Polygons `building`/`natural`, 2 Points `natural=peak`/`waterway=waterfall`), 5,339 B | `054ef42191be1b7efb1909a07ea5f6c69603bf3c2f697b3090e7f571b498449e` |
| `mt_rainier_patch_features.gpkg` | OGC GeoPackage (`GPKG`) | `EPSG:4326` (WGS 84 lon/lat) | 3 layers (`roads`, `waterways`, `landmarks`), 9 features matching GeoJSON, 147,456 B | `cb7aa892651c9b6d7f9358ef9c1e8ec046fae367278f4031256891256b8aad1d` |
| `mt_rainier_patch_features.osm` | OpenStreetMap 0.6 XML (`OSM` / `gis_core::OsmDataset`) | `EPSG:4326` (WGS 84 lon/lat) | Matching nodes, ways, closed building/meadow polygons, and tags, 4,547 B | `1222fb80b6bffd7bc1d26c3a8acb066d821261b36bae4863b26e1aee649e4f54` |

## Cross-CRS Alignment

The GeoTIFF DEM is stored in projected meters (`EPSG:32610`), while the GeoJSON, GeoPackage, and OSM vector fixtures are stored in geographic WGS 84 degrees (`EPSG:4326`) with every vertex lying strictly inside the DEM footprint. Consuming them together via `gis_core::facade` (`GeoRaster`, `GeoVector::open_reprojected`, `CrsTransform`) exercises genuine PROJ coordinate transformation and GDAL/OGR decoding end-to-end.
