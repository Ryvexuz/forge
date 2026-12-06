# Node 3.24 — GIS Core (`groups/geo/gis-core`)

`std`-only geospatial core providing:
- WGS84 (`EPSG:4326`), Web Mercator (`EPSG:3857`), and UTM (`Krueger` transverse Mercator) round-trip reprojection
- WGS84 ellipsoidal Vincenty geodesic distance
- ESRI ASCII Grid DEM loader with bilinear elevation and slope/aspect gradient sampling
- OSM XML subset loader (`node`, `way`, `nd`, `tag`) with geodesic polyline length measurement
- Slippy map tile coordinate conversions (`z/x/y`)
- 2D spatial Quadtree index for bounding-box and nearest-neighbor queries
