#!/usr/bin/env python3
"""Writes first_level/models/block.glb: a plain block of one metre around its middle, to build with."""

import json
import struct
from pathlib import Path

corners, normals, places, triangles = [], [], [], []
for axis in range(3):
    for sign in (-1, 1):
        normal = [0, 0, 0]
        normal[axis] = sign
        # Across and up, so that pictures on the four walls stand upright.
        across, up = [(2, 1), (0, 2), (0, 1)][axis]
        # Seen from outside, across goes to the right.
        turned = sign * [-1, -1, 1][axis]
        first = len(corners)
        for u, v in ((0, 0), (1, 0), (1, 1), (0, 1)):
            corner = [0, 0, 0]
            corner[axis] = sign / 2
            corner[across] = (u - 0.5) * turned
            corner[up] = v - 0.5
            corners.append(corner)
            normals.append(normal)
            places.append((u, 1 - v))
        triangles += [first + i for i in (0, 1, 2, 0, 2, 3)]

data = b"".join(struct.pack("<3f", *v) for v in corners + normals)
data += b"".join(struct.pack("<2f", *v) for v in places)
data += struct.pack(f"<{len(triangles)}H", *triangles)
count = len(corners)
views, start = [], 0
for size, target in ((12 * count, 34962), (12 * count, 34962), (8 * count, 34962), (2 * len(triangles), 34963)):
    views.append({"buffer": 0, "byteOffset": start, "byteLength": size, "target": target})
    start += size
look = {"baseColorFactor": [0.42, 0.4, 0.37, 1], "roughnessFactor": 0.9, "metallicFactor": 0}
text = json.dumps({
    "asset": {"version": "2.0", "generator": "make_block.py"},
    "scene": 0,
    "scenes": [{"nodes": [0]}],
    "nodes": [{"name": "Block", "mesh": 0}],
    "meshes": [{"name": "Block", "primitives": [
        {"attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2}, "indices": 3, "material": 0}]}],
    "materials": [{"name": "block", "pbrMetallicRoughness": look}],
    "buffers": [{"byteLength": len(data)}],
    "bufferViews": views,
    "accessors": [
        {"bufferView": 0, "componentType": 5126, "count": count, "type": "VEC3",
         "min": [-0.5] * 3, "max": [0.5] * 3},
        {"bufferView": 1, "componentType": 5126, "count": count, "type": "VEC3"},
        {"bufferView": 2, "componentType": 5126, "count": count, "type": "VEC2"},
        {"bufferView": 3, "componentType": 5123, "count": len(triangles), "type": "SCALAR"},
    ],
}, separators=(",", ":")).encode()
text += b" " * (-len(text) % 4)
data += b"\0" * (-len(data) % 4)
file = struct.pack("<4sII", b"glTF", 2, 28 + len(text) + len(data))
file += struct.pack("<I4s", len(text), b"JSON") + text + struct.pack("<I4s", len(data), b"BIN\0") + data
(Path(__file__).parent / "first_level/models/block.glb").write_bytes(file)

# The sides show outwards.
for i in range(0, len(triangles), 3):
    a, b, c = (corners[k] for k in triangles[i:i + 3])
    e, f = [y - x for x, y in zip(a, b)], [y - x for x, y in zip(a, c)]
    out = [e[1] * f[2] - e[2] * f[1], e[2] * f[0] - e[0] * f[2], e[0] * f[1] - e[1] * f[0]]
    assert sum(x * n for x, n in zip(out, normals[triangles[i]])) > 0
