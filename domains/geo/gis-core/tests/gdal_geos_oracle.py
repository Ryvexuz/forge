#!/usr/bin/env python3
"""GEOS-backed GDAL oracle for overlay parity tests. Prints a single area."""

from __future__ import annotations

import argparse
import sys


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--lib", default="")
    parser.add_argument("--libdir", default="")
    parser.add_argument("--op", required=True)
    parser.add_argument("--a", required=True)
    parser.add_argument("--b", default="")
    parser.add_argument("--extra", default="")
    args = parser.parse_args()

    try:
        from osgeo import gdal, ogr
    except ImportError as exc:
        raise SystemExit(f"osgeo.gdal is required for the GEOS oracle: {exc}") from exc

    gdal.UseExceptions()
    a = ogr.CreateGeometryFromWkt(args.a)
    b = ogr.CreateGeometryFromWkt(args.b) if args.b else None
    if a is None:
        raise SystemExit(f"invalid WKT A: {args.a}")
    if args.b and b is None:
        raise SystemExit(f"invalid WKT B: {args.b}")

    if args.op == "union":
        out = a.Union(b)
    elif args.op == "intersection":
        out = a.Intersection(b)
    elif args.op == "difference":
        out = a.Difference(b)
    elif args.op == "xor":
        out = a.SymmetricDifference(b)
    elif args.op == "buffer":
        out = a.Buffer(float(args.extra or "0"), 8)
    elif args.op == "area":
        print(float(a.GetArea()))
        return
    elif args.op == "valid":
        print(1.0 if a.IsValid() else 0.0)
        return
    else:
        raise SystemExit(f"unknown op {args.op}")

    if out is None:
        print(0.0)
        return
    print(float(out.GetArea()))


if __name__ == "__main__":
    main()
    sys.exit(0)
