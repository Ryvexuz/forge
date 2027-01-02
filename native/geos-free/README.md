# GEOS-free GDAL recipe

Forge currently stages PROJ/GDAL with GEOS enabled. Linux `libgdal.so.39`
loads `libgeos_c.so.1`. Forge itself does not call GEOS; the dependency
comes from the GDAL build.

This directory builds a **side-by-side** GDAL 3.13.3 with
`GDAL_USE_GEOS=OFF`. It does not replace the default `proj-gdal` SDK.

## Build

The comparison SDK (GEOS-linked) must already exist, or the script will
build the same pinned PROJ/GDAL dependencies except GEOS.

```bash
# After the Broadsword proj-gdal SDK is installed:
native/geos-free/build-gdal-nogeos.sh

# Optional distinct prefix:
GEOS_FREE_PREFIX=$HOME/.local/share/broadsword-sdk/proj-gdal-nogeos-9.9.0-3.13.3-linux-x86_64 \
  native/geos-free/build-gdal-nogeos.sh
```

The script writes `driver-inventory.txt` and `operation-inventory.txt`
next to the install. Those files list `ldd` output (must not mention
GEOS), raster formats, and whether `OGR_G_Union` / `Buffer` / `IsValid`
succeed.

## What still works without GEOS

Raster I/O, GeoTIFF, contours, reprojection, GeoPackage/GeoJSON/OSM
feature read and write, and `OGR_G_Transform` do not need GEOS.

GDAL geometry overlay, buffer, simplify-preserve-topology, validity and
some spatial predicates fail or degrade when GEOS is absent. Those
operations are provided by `gis_core::overlay` instead.

## Retirement

Do not delete GEOS from the default SDK in this change. Keep the
GEOS-linked build as the differential oracle until overlay parity,
driver inventory and relocation checks pass on Linux and Windows.
