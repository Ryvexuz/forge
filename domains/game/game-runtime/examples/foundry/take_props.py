#!/usr/bin/env python3
"""Packs scans of things that people leave about into the `props/` of the Foundry, Night Watch and the wood.

    take_props.py FOLDER

FOLDER has one folder with a .gltf for each scan that the ASSETS.md of those examples name. Needs numpy and Pillow, and
uses the tools of the wood beside it. Every prop stands on y = 0 with its middle at the origin.
"""

import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "wood"))

from take_models import Scan, write  # noqa: E402

# Which there are in each example, and how many pixels the sides of their pictures have.
LARGE, SMALL = 1024, 512
PROPS = {
    "foundry": {"barrel_stove": LARGE, "WoodenTable_03": LARGE, "wooden_stool_01": SMALL, "metal_toolbox": LARGE, "bench_vice_01": SMALL,
                "cross_pein_hammer": SMALL, "sledgehammer_01": SMALL, "pipe_wrench": SMALL, "small_oil_can_01": SMALL,
                "can_rusted": SMALL, "wooden_broom": SMALL, "wooden_ladder": LARGE, "wooden_bucket_01": LARGE, "wooden_crate_01": LARGE},
    "night_watch": {"wine_barrel_01": LARGE, "wooden_crate_02": LARGE, "wooden_bucket_01": LARGE, "wooden_ladder": LARGE,
                    "wooden_broom": SMALL, "wicker_basket_01": LARGE, "wooden_axe": SMALL, "wooden_stool_01": SMALL, "metal_jug": SMALL},
    "wood": {"stone_fire_pit": LARGE, "wooden_stool_01": SMALL, "wooden_axe": SMALL, "wicker_basket_01": LARGE,
             "wooden_bucket_01": LARGE, "metal_jug": SMALL},
}
# Where it is not that of the scan.
NAMES = {"WoodenTable_03": "workbench", "wooden_axe": "axe", "small_oil_can_01": "oil_can", "cross_pein_hammer": "hammer"}


def name_of(scan):
    name = NAMES.get(scan, scan)
    return name[:-3] if name[-3:-2] == "_" and name[-2:].isdigit() else name


def parts_of(scan):
    """Triangles by material with every node in its place, the whole thing on the floor."""
    parts = {}
    for turned, moved, mesh in scan.placed():
        for material, at, normal, uv, index in scan.parts(mesh):
            parts.setdefault(material, []).append((at @ turned.T + moved, normal @ turned.T, uv, index.ravel()))
    corners = np.concatenate([p[0] for some in parts.values() for p in some])
    low, high = corners.min(0), corners.max(0)
    foot = np.array([(low[0] + high[0]) / 2, low[1], (low[2] + high[2]) / 2])
    return {m: [(at - foot, *rest) for at, *rest in some] for m, some in parts.items()}


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    for example, props in PROPS.items():
        folder = HERE.parent / example / "props"
        folder.mkdir(exist_ok=True)
        for name, side in props.items():
            scan = Scan(Path(sys.argv[1]) / name)
            write(folder / f"{name_of(name)}.glb", scan, parts_of(scan), metals=True, side=side)
