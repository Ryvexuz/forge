#!/usr/bin/env python3
"""In-process GEOS-backed GDAL overlay timing on the same squares as overlay_bench."""

from __future__ import annotations

import time

from osgeo import ogr

A = ogr.CreateGeometryFromWkt("POLYGON ((0 0, 2 0, 2 2, 0 2, 0 0))")
B = ogr.CreateGeometryFromWkt("POLYGON ((1 1, 3 1, 3 3, 1 3, 1 1))")
N = 2000
acc = 0.0
start = time.perf_counter()
for _ in range(N):
    acc += A.Union(B).GetArea()
    acc += A.Intersection(B).GetArea()
elapsed_ms = (time.perf_counter() - start) * 1e3
print(f"GEOS-backed GDAL: {N} union+intersection pairs in {elapsed_ms:.3f} ms (checksum {acc:.6f})")
