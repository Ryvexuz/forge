#!/usr/bin/env python3
"""Deterministic first-party generator for `domains/geo/gis-core/test_data`.

Generates all four real GIS fixtures used by `gis-core` (`tests/facade_real.rs`)
and `desktop-studio` (`tests/geo_real_e2e.rs`) using staged GDAL/PROJ CLI tools:

  - `mt_rainier_patch_utm10n.tif` (65x65 Float32 GeoTIFF, EPSG:32610, 30 m)
  - `mt_rainier_patch_features.geojson` (RFC 7946 GeoJSON, EPSG:4326, 9 features)
  - `mt_rainier_patch_features.gpkg` (3-layer GeoPackage: roads/waterways/landmarks)
  - `mt_rainier_patch_features.osm` (OSM 0.6 XML matching the same 9 features)

Usage:
  python3 domains/geo/gis-core/test_data/generate_fixtures.py
  python3 domains/geo/gis-core/test_data/generate_fixtures.py --check
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from xml.sax.saxutils import escape

NCOLS = 65
NROWS = 65
CELLSIZE = 30.0
XLLCORNER = 595_600.0
YLLCORNER = 5_181_050.0
PATCH_SPAN = NCOLS * CELLSIZE  # 1950.0 m
NODATA = -9999
FIXED_GPKG_TIMESTAMP = "2026-12-17T00:00:00.000Z"

FEATURES: list[dict] = [
    {
        "id": 1,
        "layer": "roads",
        "geom": "LineString",
        "props": {"name": "Paradise Valley Rd", "highway": "secondary", "surface": "asphalt"},
        "uvs": [(0.08, 0.22), (0.22, 0.25), (0.38, 0.29), (0.54, 0.27), (0.70, 0.22), (0.88, 0.18)],
    },
    {
        "id": 2,
        "layer": "roads",
        "geom": "LineString",
        "props": {"name": "Skyline Trail", "highway": "path", "sac_scale": "mountain_hiking"},
        "uvs": [(0.38, 0.29), (0.42, 0.42), (0.50, 0.54), (0.41, 0.68), (0.45, 0.82), (0.58, 0.86)],
    },
    {
        "id": 3,
        "layer": "roads",
        "geom": "LineString",
        "props": {"name": "Glacier Vista Spur", "highway": "track"},
        "uvs": [(0.42, 0.42), (0.31, 0.50), (0.22, 0.62), (0.16, 0.74)],
    },
    {
        "id": 4,
        "layer": "waterways",
        "geom": "LineString",
        "props": {"name": "Edith Creek", "waterway": "stream"},
        "uvs": [(0.75, 0.92), (0.71, 0.74), (0.66, 0.55), (0.68, 0.36), (0.73, 0.16), (0.76, 0.06)],
    },
    {
        "id": 5,
        "layer": "waterways",
        "geom": "LineString",
        "props": {"name": "Paradise River", "waterway": "river"},
        "uvs": [(0.12, 0.12), (0.35, 0.14), (0.58, 0.15), (0.73, 0.16), (0.90, 0.10)],
    },
    {
        "id": 6,
        "layer": "landmarks",
        "geom": "Polygon",
        "props": {"name": "Paradise Inn", "building": "hotel", "tourism": "alpine_hut"},
        "uvs": [(0.35, 0.28), (0.41, 0.28), (0.41, 0.33), (0.35, 0.33), (0.35, 0.28)],
    },
    {
        "id": 7,
        "layer": "landmarks",
        "geom": "Polygon",
        "props": {"name": "Paradise Alpine Meadow", "natural": "meadow"},
        "uvs": [(0.18, 0.36), (0.32, 0.38), (0.34, 0.48), (0.20, 0.47), (0.18, 0.36)],
    },
    {
        "id": 8,
        "layer": "landmarks",
        "geom": "Point",
        "props": {"name": "Panorama Point", "natural": "peak", "ele": None},
        "uvs": [(0.45, 0.82)],
    },
    {
        "id": 9,
        "layer": "landmarks",
        "geom": "Point",
        "props": {"name": "Myrtle Falls", "waterway": "waterfall", "tourism": "viewpoint"},
        "uvs": [(0.68, 0.36)],
    },
]


def elevation_m(u: float, v: float) -> float:
    """First-party analytical alpine terrain surface over normalized patch [0, 1]^2."""
    slope = 1520.0 + 440.0 * v + 35.0 * (1.0 - abs(u - 0.42))
    panorama_ridge = 175.0 * math.exp(-(((u - 0.43) / 0.24) ** 2 + ((v - 0.84) / 0.26) ** 2))
    west_shoulder = 72.0 * math.exp(-(((u - 0.18) / 0.20) ** 2 + ((v - 0.62) / 0.22) ** 2))
    creek_x = 0.72 - 0.06 * math.sin(v * math.pi)
    edith_canyon = -155.0 * math.exp(-(((u - creek_x) / 0.085) ** 2))
    river_y = 0.13 + 0.025 * math.sin(u * math.pi)
    paradise_valley = -125.0 * math.exp(-(((v - river_y) / 0.12) ** 2))
    micro_relief = 14.0 * math.sin(u * 4.0 * math.pi) * math.cos(v * 3.0 * math.pi)
    return slope + panorama_ridge + west_shoulder + edith_canyon + paradise_valley + micro_relief


def find_gdal_dir(override: str | None) -> Path:
    if override:
        p = Path(override).resolve()
        if (p / "bin" / "gdal_translate").is_file():
            return p
        raise SystemExit(f"gdal_translate not found under --gdal-dir={p}")
    forge_root = Path(__file__).resolve().parents[4]
    candidates = sorted((forge_root / "shared" / "native").glob("proj-gdal-*"))
    for cand in candidates:
        if (cand / "bin" / "gdal_translate").is_file():
            return cand
    raise SystemExit(
        f"No staged proj-gdal-* SDK found under {forge_root / 'shared' / 'native'}; "
        "run scripts/stage_linux_native.py or pass --gdal-dir"
    )


def gdal_env(gdal_dir: Path) -> dict[str, str]:
    env = dict(os.environ)
    lib_dir = str(gdal_dir / "lib")
    existing = env.get("LD_LIBRARY_PATH", "")
    env["LD_LIBRARY_PATH"] = f"{lib_dir}:{existing}" if existing else lib_dir
    env["PROJ_DATA"] = str(gdal_dir / "share" / "proj")
    env["GDAL_DATA"] = str(gdal_dir / "share" / "gdal")
    return env


def project_utm_to_wgs84(
    gdal_dir: Path, env: dict[str, str], uvs: list[tuple[float, float]]
) -> list[tuple[float, float]]:
    lines = [f"{XLLCORNER + u * PATCH_SPAN:.6f} {YLLCORNER + v * PATCH_SPAN:.6f}" for u, v in uvs]
    out = subprocess.check_output(
        [str(gdal_dir / "bin" / "cs2cs"), "EPSG:32610", "EPSG:4326", "-f", "%.7f"],
        input="\n".join(lines) + "\n",
        text=True,
        env=env,
    )
    coords: list[tuple[float, float]] = []
    for line in out.strip().splitlines():
        lat_s, lon_s = line.split()[:2]
        coords.append((round(float(lon_s), 7), round(float(lat_s), 7)))
    return coords


def build_fixtures(out_dir: Path, gdal_dir: Path) -> dict[str, str]:
    out_dir.mkdir(parents=True, exist_ok=True)
    env = gdal_env(gdal_dir)

    with tempfile.TemporaryDirectory(prefix="gis_core_fixture_gen_") as tmp_s:
        tmp = Path(tmp_s)

        # 1. Analytical 65x65 Float32 GeoTIFF in EPSG:32610.
        asc_path = tmp / "mt_rainier_patch_utm10n.asc"
        rows_txt = [
            f"ncols        {NCOLS}",
            f"nrows        {NROWS}",
            f"xllcorner    {XLLCORNER:.1f}",
            f"yllcorner    {YLLCORNER:.1f}",
            f"cellsize     {CELLSIZE:.1f}",
            f"NODATA_value {NODATA}",
        ]
        for row in range(NROWS):
            v = (NROWS - 1 - row + 0.5) / NROWS
            vals = [f"{elevation_m((col + 0.5) / NCOLS, v):.3f}" for col in range(NCOLS)]
            rows_txt.append(" ".join(vals))
        asc_path.write_text("\n".join(rows_txt) + "\n", encoding="utf-8")

        tif_path = out_dir / "mt_rainier_patch_utm10n.tif"
        if tif_path.exists():
            tif_path.unlink()
        subprocess.check_call(
            [
                str(gdal_dir / "bin" / "gdal_translate"),
                "-q",
                "-of",
                "GTiff",
                "-ot",
                "Float32",
                "-a_srs",
                "EPSG:32610",
                "-a_nodata",
                str(NODATA),
                "-co",
                "COMPRESS=DEFLATE",
                "-co",
                "PREDICTOR=3",
                str(asc_path),
                str(tif_path),
            ],
            env=env,
        )

        # 2. Project all 9 vector features from UTM 10N to WGS84 via staged PROJ `cs2cs`.
        geojson_features: list[dict] = []
        layer_buckets: dict[str, list[dict]] = {"roads": [], "waterways": [], "landmarks": []}
        osm_nodes: list[str] = []
        osm_ways: list[str] = []
        next_node_id = 1001
        next_way_id = 2001

        for spec in FEATURES:
            props = dict(spec["props"])
            if props.get("ele") is None and "ele" in props:
                u0, v0 = spec["uvs"][0]
                props["ele"] = f"{elevation_m(u0, v0):.1f}"
            lonlats = project_utm_to_wgs84(gdal_dir, env, spec["uvs"])
            geom_type = spec["geom"]
            if geom_type == "Point":
                geom = {"type": "Point", "coordinates": [lonlats[0][0], lonlats[0][1]]}
            elif geom_type == "LineString":
                geom = {"type": "LineString", "coordinates": [[x, y] for x, y in lonlats]}
            elif geom_type == "Polygon":
                geom = {"type": "Polygon", "coordinates": [[[x, y] for x, y in lonlats]]}
            else:
                raise ValueError(f"unsupported geometry type: {geom_type}")

            feat = {"type": "Feature", "id": spec["id"], "properties": props, "geometry": geom}
            geojson_features.append(feat)
            layer_buckets[spec["layer"]].append(feat)

            if geom_type == "Point":
                lon, lat = lonlats[0]
                nid = next_node_id
                next_node_id += 1
                tags = "".join(
                    f'    <tag k="{escape(k)}" v="{escape(str(val))}"/>\n'
                    for k, val in props.items()
                )
                osm_nodes.append(
                    f'  <node id="{nid}" version="1" lat="{lat:.7f}" lon="{lon:.7f}">\n{tags}  </node>'
                )
            else:
                ring = lonlats[:-1] if geom_type == "Polygon" else lonlats
                nd_ids: list[int] = []
                for lon, lat in ring:
                    nid = next_node_id
                    next_node_id += 1
                    nd_ids.append(nid)
                    osm_nodes.append(
                        f'  <node id="{nid}" version="1" lat="{lat:.7f}" lon="{lon:.7f}"/>'
                    )
                if geom_type == "Polygon":
                    nd_ids.append(nd_ids[0])
                wid = next_way_id
                next_way_id += 1
                nds = "".join(f'    <nd ref="{nid}"/>\n' for nid in nd_ids)
                tags = "".join(
                    f'    <tag k="{escape(k)}" v="{escape(str(val))}"/>\n'
                    for k, val in props.items()
                )
                osm_ways.append(f'  <way id="{wid}" version="1">\n{nds}{tags}  </way>')

        geojson_path = out_dir / "mt_rainier_patch_features.geojson"
        geojson_doc = {
            "type": "FeatureCollection",
            "name": "mt_rainier_patch_features",
            "features": geojson_features,
        }
        geojson_path.write_text(json.dumps(geojson_doc, indent=2) + "\n", encoding="utf-8")

        osm_path = out_dir / "mt_rainier_patch_features.osm"
        osm_lines = [
            '<?xml version="1.0" encoding="UTF-8"?>',
            '<osm version="0.6" generator="broadsword-gis-core-fixture-gen">',
            *osm_nodes,
            *osm_ways,
            "</osm>",
        ]
        osm_path.write_text("\n".join(osm_lines) + "\n", encoding="utf-8")

        # 3. Multi-layer GeoPackage via staged GDAL `ogr2ogr` with deterministic timestamps.
        gpkg_path = out_dir / "mt_rainier_patch_features.gpkg"
        if gpkg_path.exists():
            gpkg_path.unlink()
        for idx, (layer_name, feats) in enumerate(layer_buckets.items()):
            layer_gj = tmp / f"{layer_name}.geojson"
            layer_gj.write_text(
                json.dumps({"type": "FeatureCollection", "name": layer_name, "features": feats}),
                encoding="utf-8",
            )
            cmd = [str(gdal_dir / "bin" / "ogr2ogr"), "-f", "GPKG"]
            if idx > 0:
                cmd.append("-update")
            cmd.extend(["-nln", layer_name, str(gpkg_path), str(layer_gj)])
            subprocess.check_call(cmd, env=env)

        with sqlite3.connect(gpkg_path) as conn:
            conn.execute("UPDATE gpkg_contents SET last_change = ?", (FIXED_GPKG_TIMESTAMP,))
            conn.execute(
                "UPDATE gpkg_metadata_reference SET timestamp = ?", (FIXED_GPKG_TIMESTAMP,)
            )
            conn.commit()
            conn.execute("VACUUM")

    digests: dict[str, str] = {}
    for name in (
        "mt_rainier_patch_utm10n.tif",
        "mt_rainier_patch_features.geojson",
        "mt_rainier_patch_features.gpkg",
        "mt_rainier_patch_features.osm",
    ):
        digests[name] = hashlib.sha256((out_dir / name).read_bytes()).hexdigest()
    return digests


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gdal-dir", help="Path to staged proj-gdal-* directory")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Regenerate into a temp dir and verify SHA-256 parity with committed fixtures",
    )
    args = parser.parse_args()

    out_dir = Path(__file__).resolve().parent
    gdal_dir = find_gdal_dir(args.gdal_dir)

    if args.check:
        with tempfile.TemporaryDirectory(prefix="gis_core_fixture_check_") as tmp_s:
            tmp_dir = Path(tmp_s)
            fresh = build_fixtures(tmp_dir, gdal_dir)
            mismatches = []
            for name, expected in fresh.items():
                actual = hashlib.sha256((out_dir / name).read_bytes()).hexdigest()
                if actual != expected:
                    mismatches.append((name, actual, expected))
            if mismatches:
                for name, actual, expected in mismatches:
                    print(f"MISMATCH {name}: committed={actual} generated={expected}", file=sys.stderr)
                return 1
            print("OK: all 4 gis-core fixtures match generate_fixtures.py byte-for-byte")
            return 0

    digests = build_fixtures(out_dir, gdal_dir)
    for name, digest in digests.items():
        size = (out_dir / name).stat().st_size
        print(f"{digest}  {size:>7} B  {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
