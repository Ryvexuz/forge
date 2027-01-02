#!/usr/bin/env python3
"""GEOS-backed GDAL oracle for overlay parity tests. Prints a single number."""

from __future__ import annotations

import argparse
import ctypes
import os
import sys
from ctypes import POINTER, byref, c_char_p, c_double, c_int, c_void_p
from pathlib import Path


def staged_lib() -> tuple[Path, Path] | None:
    home = Path.home()
    candidates = []
    for key in ("FORGE_PROJ_GDAL_DIR",):
        raw = os.environ.get(key, "").strip()
        if raw:
            candidates.append(Path(raw))
    prefix = os.environ.get("BROADSWORD_SDK_PREFIX", "").strip()
    if prefix:
        candidates.append(Path(prefix) / "proj-gdal-9.9.0-3.13.3-linux-x86_64")
    candidates.append(home / ".local/share/broadsword-sdk/proj-gdal-9.9.0-3.13.3-linux-x86_64")
    candidates.append(Path("/workspace/shared/native/proj-gdal-3.13.3"))
    for root in candidates:
        for name in ("lib/libgdal.so.39", "lib/libgdal.so"):
            lib = root / name
            if lib.is_file():
                return lib, root / "lib"
        if root.is_file() and root.name.startswith("libgdal"):
            return root, root.parent
    return None


class CtypesOracle:
    def __init__(self, lib_path: Path, libdir: Path) -> None:
        os.environ["LD_LIBRARY_PATH"] = str(libdir) + (
            ":" + os.environ["LD_LIBRARY_PATH"] if os.environ.get("LD_LIBRARY_PATH") else ""
        )
        self.lib = ctypes.CDLL(str(lib_path))
        self.lib.GDALAllRegister()
        self.lib.OGR_G_CreateFromWkt.argtypes = [POINTER(c_char_p), c_void_p, POINTER(c_void_p)]
        self.lib.OGR_G_CreateFromWkt.restype = c_int
        self.lib.OGR_G_DestroyGeometry.argtypes = [c_void_p]
        self.lib.OGR_G_Area.argtypes = [c_void_p]
        self.lib.OGR_G_Area.restype = c_double
        self.lib.OGR_G_Union.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Union.restype = c_void_p
        self.lib.OGR_G_Intersection.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Intersection.restype = c_void_p
        self.lib.OGR_G_Difference.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Difference.restype = c_void_p
        self.lib.OGR_G_SymmetricDifference.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_SymmetricDifference.restype = c_void_p
        self.lib.OGR_G_Buffer.argtypes = [c_void_p, c_double, c_int]
        self.lib.OGR_G_Buffer.restype = c_void_p
        self.lib.OGR_G_IsValid.argtypes = [c_void_p]
        self.lib.OGR_G_IsValid.restype = c_int
        self.lib.OGR_G_Contains.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Contains.restype = c_int
        self.lib.OGR_G_Intersects.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Intersects.restype = c_int
        self.lib.OGR_G_Touches.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Touches.restype = c_int
        self.lib.OGR_G_Overlaps.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Overlaps.restype = c_int
        self.lib.OGR_G_Within.argtypes = [c_void_p, c_void_p]
        self.lib.OGR_G_Within.restype = c_int
        if hasattr(self.lib, "OGR_G_MakeValid"):
            self.lib.OGR_G_MakeValid.argtypes = [c_void_p]
            self.lib.OGR_G_MakeValid.restype = c_void_p

    def from_wkt(self, wkt: str) -> c_void_p:
        handle = c_void_p()
        raw = c_char_p(wkt.encode("utf-8"))
        err = self.lib.OGR_G_CreateFromWkt(byref(raw), None, byref(handle))
        if err != 0 or not handle:
            raise SystemExit(f"CreateFromWkt failed for {wkt}")
        return handle

    def area(self, geom: c_void_p) -> float:
        return float(self.lib.OGR_G_Area(geom))

    def count(self, geom: c_void_p, metric: str) -> int:
        """Number of non-empty polygons ("parts") or interior rings ("holes")."""
        lib = self.lib
        lib.OGR_G_GetGeometryName.argtypes = [c_void_p]
        lib.OGR_G_GetGeometryName.restype = c_char_p
        lib.OGR_G_GetGeometryCount.argtypes = [c_void_p]
        lib.OGR_G_GetGeometryRef.argtypes = [c_void_p, c_int]
        lib.OGR_G_GetGeometryRef.restype = c_void_p
        lib.OGR_G_IsEmpty.argtypes = [c_void_p]
        if lib.OGR_G_IsEmpty(geom):
            return 0
        if lib.OGR_G_GetGeometryName(geom) == b"POLYGON":
            return 1 if metric == "parts" else lib.OGR_G_GetGeometryCount(geom) - 1
        return sum(
            self.count(lib.OGR_G_GetGeometryRef(geom, i), metric)
            for i in range(lib.OGR_G_GetGeometryCount(geom))
            if lib.OGR_G_GetGeometryName(lib.OGR_G_GetGeometryRef(geom, i))
            in (b"POLYGON", b"MULTIPOLYGON", b"GEOMETRYCOLLECTION")
        )


def run_ctypes(op: str, wkt_a: str, wkt_b: str, extra: str, metric: str) -> float:
    found = staged_lib()
    if found is None:
        raise RuntimeError("staged GEOS-backed GDAL not found")
    oracle = CtypesOracle(*found)
    a = oracle.from_wkt(wkt_a)
    b = oracle.from_wkt(wkt_b) if wkt_b else None
    out = None
    try:
        if op == "union":
            out = oracle.lib.OGR_G_Union(a, b)
        elif op == "intersection":
            out = oracle.lib.OGR_G_Intersection(a, b)
        elif op == "difference":
            out = oracle.lib.OGR_G_Difference(a, b)
        elif op == "xor":
            out = oracle.lib.OGR_G_SymmetricDifference(a, b)
        elif op == "buffer":
            out = oracle.lib.OGR_G_Buffer(a, c_double(float(extra or "0")), c_int(8))
        elif op == "area":
            return oracle.area(a)
        elif op == "valid":
            return 1.0 if oracle.lib.OGR_G_IsValid(a) else 0.0
        elif op == "make_valid":
            if not hasattr(oracle.lib, "OGR_G_MakeValid"):
                raise SystemExit("OGR_G_MakeValid unavailable")
            out = oracle.lib.OGR_G_MakeValid(a)
        elif op == "contains":
            return 1.0 if oracle.lib.OGR_G_Contains(a, b) else 0.0
        elif op == "intersects":
            return 1.0 if oracle.lib.OGR_G_Intersects(a, b) else 0.0
        elif op == "touches":
            return 1.0 if oracle.lib.OGR_G_Touches(a, b) else 0.0
        elif op == "overlaps":
            return 1.0 if oracle.lib.OGR_G_Overlaps(a, b) else 0.0
        elif op == "within":
            return 1.0 if oracle.lib.OGR_G_Within(a, b) else 0.0
        else:
            raise SystemExit(f"unknown op {op}")
        if not out:
            raise RuntimeError(f"GDAL returned NULL for {op}")
        return oracle.area(out) if metric == "area" else oracle.count(out, metric)
    finally:
        if out:
            oracle.lib.OGR_G_DestroyGeometry(out)
        oracle.lib.OGR_G_DestroyGeometry(a)
        if b:
            oracle.lib.OGR_G_DestroyGeometry(b)


def run_osgeo(op: str, wkt_a: str, wkt_b: str, extra: str) -> float:
    from osgeo import gdal, ogr

    gdal.UseExceptions()
    a = ogr.CreateGeometryFromWkt(wkt_a)
    b = ogr.CreateGeometryFromWkt(wkt_b) if wkt_b else None
    if a is None:
        raise SystemExit(f"invalid WKT A: {wkt_a}")
    if wkt_b and b is None:
        raise SystemExit(f"invalid WKT B: {wkt_b}")
    if op == "union":
        out = a.Union(b)
    elif op == "intersection":
        out = a.Intersection(b)
    elif op == "difference":
        out = a.Difference(b)
    elif op == "xor":
        out = a.SymmetricDifference(b)
    elif op == "buffer":
        out = a.Buffer(float(extra or "0"), 8)
    elif op == "area":
        return float(a.GetArea())
    elif op == "valid":
        return 1.0 if a.IsValid() else 0.0
    elif op == "make_valid":
        out = a.MakeValid()
    elif op == "contains":
        return 1.0 if a.Contains(b) else 0.0
    elif op == "intersects":
        return 1.0 if a.Intersects(b) else 0.0
    elif op == "touches":
        return 1.0 if a.Touches(b) else 0.0
    elif op == "overlaps":
        return 1.0 if a.Overlaps(b) else 0.0
    elif op == "within":
        return 1.0 if a.Within(b) else 0.0
    else:
        raise SystemExit(f"unknown op {op}")
    if out is None:
        raise RuntimeError(f"GDAL returned NULL for {op}")
    return float(out.GetArea())


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lib", default="")
    parser.add_argument("--libdir", default="")
    parser.add_argument("--op", required=True)
    parser.add_argument("--a", required=True)
    parser.add_argument("--b", default="")
    parser.add_argument("--extra", default="")
    parser.add_argument("--metric", default="area", choices=["area", "parts", "holes"])
    args = parser.parse_args()
    try:
        print(run_ctypes(args.op, args.a, args.b, args.extra, args.metric))
        return
    except Exception as ctypes_err:
        # The osgeo fallback only measures area.
        if args.metric != "area":
            raise
        try:
            print(run_osgeo(args.op, args.a, args.b, args.extra))
            return
        except Exception as osgeo_err:
            raise SystemExit(
                "GEOS oracle unavailable: staged GDAL failed "
                f"({ctypes_err}); osgeo failed ({osgeo_err})"
            ) from osgeo_err


if __name__ == "__main__":
    main()
    sys.exit(0)
