# Node 3.24 — GIS Core (`groups/geo/gis-core`)

`std`-only geospatial core providing:
- WGS84 (`EPSG:4326`), Web Mercator (`EPSG:3857`), and UTM (`Krueger` transverse Mercator) round-trip reprojection
- WGS84 ellipsoidal Vincenty geodesic distance
- ESRI ASCII Grid DEM loader with bilinear elevation and slope/aspect gradient sampling
- OSM XML subset loader (`node`, `way`, `nd`, `tag`) with geodesic polyline length measurement
- Slippy map tile coordinate conversions (`z/x/y`)
- 2D spatial Quadtree index for bounding-box and nearest-neighbor queries
- Owned planar overlay, buffer, validity and topology (`overlay`) as the
  in-house successor to GEOS-backed GDAL geometry operations. GEOS remains
  the comparison provider until retirement.

## Pure Rust import limits

The OSM subset reads named WGS84 `lon` and `lat` attributes in degrees.
Longitude must be in [-180, 180] and latitude in [-90, 90]. Duplicate IDs
within a feature type are errors. Node and way IDs have separate namespaces.
Way lengths are in metres. The subset does not validate complete XML documents,
decode entities, or infer an axis swap when both values are in range.

ASCII grids use paired lower-left corner or paired lower-left center headers,
positive square cells, finite heights and a finite missing-value sentinel
(default `-9999`). Rows run north to south. Samples with a missing contributor
return `None`. A missing neighbor with zero weight leaves the sample unchanged.
Heights keep their original numeric units. Slope assumes matching horizontal
and vertical units. Callers must supply and check CRS, datum, units and scale
before registering a grid with a map. ASCII import alone does not establish them.
