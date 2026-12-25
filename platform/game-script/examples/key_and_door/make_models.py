#!/usr/bin/env python3
"""Writes the models of this game to models/. They are made of numbers in this file only.

Run it from anywhere, then update the sizes and hashes in levels/*.bslevel, which the game
checks. Everything faces -Z, like cameras and `entity:look_at`.
"""

import json
import math
import random
import struct
from pathlib import Path

STONE = {"color": (0.17, 0.16, 0.18), "rough": 0.9}
STONE_LIGHT = {"color": (0.23, 0.215, 0.205), "rough": 0.85}
WALL = {"color": (0.22, 0.25, 0.33), "rough": 0.9}
WALL_LIGHT = {"color": (0.28, 0.31, 0.40), "rough": 0.85}
WOOD = {"color": (0.26, 0.12, 0.05), "rough": 0.7}
IRON = {"color": (0.20, 0.20, 0.22), "rough": 0.45, "metal": 1.0}
GOLD = {"color": (1.00, 0.62, 0.16), "rough": 0.3, "metal": 1.0, "glow": (0.25, 0.14, 0.02)}
SKIN = {"color": (0.62, 0.36, 0.24), "rough": 0.6}
DARK = {"color": (0.02, 0.02, 0.03), "rough": 0.4}
BLUE = {"color": (0.05, 0.22, 0.55), "rough": 0.7}
NAVY = {"color": (0.03, 0.05, 0.12), "rough": 0.8}
RED = {"color": (0.55, 0.05, 0.04), "rough": 0.5}
STEEL = {"color": (0.45, 0.47, 0.50), "rough": 0.35, "metal": 1.0}


def sub(a, b):
    return tuple(x - y for x, y in zip(a, b))


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def dot(a, b):
    return sum(x * y for x, y in zip(a, b))


def unit(v):
    length = math.sqrt(dot(v, v))
    return tuple(x / length for x in v)


class Model:
    """Triangles by material, each corner with a normal and the joint that moves it."""

    def __init__(self):
        self.parts = {}

    def polygon(self, points, outside, material, joint=0, normals=None):
        """A flat, convex polygon. `outside` is a direction that points out of the thing."""
        normal = unit(cross(sub(points[1], points[0]), sub(points[2], points[0])))
        if dot(normal, outside) < 0:
            normal = tuple(-x for x in normal)
            points = points[::-1]
            normals = normals and normals[::-1]
        key = json.dumps(material, sort_keys=True)
        vertices, indices = self.parts.setdefault(key, ([], []))
        first = len(vertices)
        for number, point in enumerate(points):
            vertices.append((point, normals[number] if normals else normal, joint))
        for corner in range(1, len(points) - 1):
            indices += [first, first + corner, first + corner + 1]

    def box(self, middle, size, material, bevel=0.03, joint=0, faces="xXyYzZ"):
        """A box with cut edges. `faces` leaves out sides that nobody sees."""
        half = [s / 2 for s in size]
        inner = [h - min(bevel, h / 2) for h in half]
        shown = {(axis, sign) for axis in range(3) for sign in (-1, 1)
                 if "xyz"[axis].upper() * (sign > 0) + "xyz"[axis] * (sign < 0) in faces}

        def corner(signs, flat):
            """The corner in the direction of `signs` that belongs to the side `flat`."""
            return tuple(middle[k] + signs[k] * (half[k] if k == flat else inner[k])
                         for k in range(3))

        for axis, sign in sorted(shown):
            u, v = (axis + 1) % 3, (axis + 2) % 3
            points = []
            for a, b in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
                signs = [0, 0, 0]
                signs[axis], signs[u], signs[v] = sign, a, b
                points.append(corner(signs, axis))
            outside = tuple(sign if k == axis else 0 for k in range(3))
            self.polygon(points, outside, material, joint)
        if bevel == 0:
            return
        for a in range(3):
            b, along = (a + 1) % 3, (a + 2) % 3
            for sa in (-1, 1):
                for sb in (-1, 1):
                    if (a, sa) not in shown or (b, sb) not in shown:
                        continue
                    signs = [0, 0, 0]
                    signs[a], signs[b] = sa, sb
                    points = []
                    for flat, end in ((a, -1), (a, 1), (b, 1), (b, -1)):
                        signs[along] = end
                        points.append(corner(signs, flat))
                    signs[along] = 0
                    self.polygon(points, tuple(signs), material, joint)
        for signs in [(x, y, z) for x in (-1, 1) for y in (-1, 1) for z in (-1, 1)]:
            if all((k, signs[k]) in shown for k in range(3)):
                points = [corner(signs, flat) for flat in range(3)]
                self.polygon(points, signs, material, joint)

    def round(self, point, rows, columns, material, joint=0):
        """A smooth surface. `point(u, v)` gives a position and a normal for shares from 0 to 1."""
        grid = [[point(c / columns, r / rows) for c in range(columns + 1)] for r in range(rows + 1)]
        for r in range(rows):
            for c in range(columns):
                around = [grid[r][c], grid[r][c + 1], grid[r + 1][c + 1], grid[r + 1][c]]
                # Leave out sides without a length, at the poles of a ball.
                corners = [p for n, p in enumerate(around)
                           if math.dist(p[0], around[n - 1][0]) > 1e-6]
                normals = [p[1] for p in corners]
                outside = tuple(sum(n[k] for n in normals) for k in range(3))
                self.polygon([p[0] for p in corners], outside, material, joint, normals)

    def ball(self, middle, radii, material, joint=0):
        def point(u, v):
            around, down = u * math.tau, v * math.pi
            n = (math.sin(down) * math.cos(around), math.cos(down),
                 math.sin(down) * math.sin(around))
            normal = unit(tuple(n[k] / radii[k] for k in range(3)))
            return tuple(middle[k] + radii[k] * n[k] for k in range(3)), normal
        self.round(point, 10, 16, material, joint)

    def ring(self, middle, radius, thickness, material):
        """A ring that stands upright and faces -Z."""
        def point(u, v):
            around, across = u * math.tau, v * math.tau
            out = (math.cos(around), math.sin(around), 0.0)
            normal = tuple(o * math.cos(across) for o in out[:2]) + (math.sin(across),)
            return (tuple(middle[k] + radius * out[k] + thickness * normal[k] for k in range(3)),
                    normal)
        self.round(point, 8, 20, material)

    def save(self, path, joints=(), clips=()):
        """Writes a .glb. `joints` are (name, parent, position), parents first."""
        data = bytearray()
        views, accessors = [], []

        def accessor(rows, kind, component, code, bounds=False, target=None):
            while len(data) % 4:
                data.append(0)
            start = len(data)
            for row in rows:
                data.extend(struct.pack(f"<{len(row)}{code}", *row))
            view = {"buffer": 0, "byteOffset": start, "byteLength": len(data) - start}
            if target:
                view["target"] = target
            views.append(view)
            entry = {"bufferView": len(views) - 1, "componentType": component,
                     "count": len(rows), "type": kind}
            if bounds:
                # As the numbers are stored, so that nothing lies outside by a rounding error.
                stored = [struct.unpack(f"<{len(r)}f", struct.pack(f"<{len(r)}f", *r)) for r in rows]
                entry["min"] = [min(c) for c in zip(*stored)]
                entry["max"] = [max(c) for c in zip(*stored)]
            accessors.append(entry)
            return len(accessors) - 1

        primitives, materials = [], []
        for key, (vertices, indices) in self.parts.items():
            look = json.loads(key)
            material = {"pbrMetallicRoughness": {
                "baseColorFactor": [*look["color"], 1.0],
                "roughnessFactor": look["rough"],
                "metallicFactor": look.get("metal", 0.0)}}
            if "glow" in look:
                material["emissiveFactor"] = look["glow"]
            materials.append(material)
            attributes = {
                "POSITION": accessor([v[0] for v in vertices], "VEC3", 5126, "f", True, 34962),
                "NORMAL": accessor([v[1] for v in vertices], "VEC3", 5126, "f", False, 34962)}
            if joints:
                on = [(v[2], 0, 0, 0) for v in vertices]
                attributes["JOINTS_0"] = accessor(on, "VEC4", 5121, "B", False, 34962)
                full = [(1.0, 0.0, 0.0, 0.0)] * len(vertices)
                attributes["WEIGHTS_0"] = accessor(full, "VEC4", 5126, "f", False, 34962)
            assert len(vertices) < 65536
            primitives.append({"attributes": attributes, "material": len(materials) - 1,
                               "indices": accessor([(i,) for i in indices], "SCALAR", 5123, "H",
                                                   False, 34963)})

        name = path.stem.replace("_", " ").capitalize()
        document = {"asset": {"version": "2.0", "generator": "make_models.py"}, "scene": 0,
                    "scenes": [{"nodes": [0]}], "nodes": [{"name": name, "mesh": 0}],
                    "meshes": [{"name": name, "primitives": primitives}], "materials": materials}
        if joints:
            at = {}
            back = []
            for number, (joint, parent, place) in enumerate(joints):
                at[joint] = place
                node = {"name": joint, "translation": sub(place, at.get(parent, (0, 0, 0)))}
                document["nodes"].append(node)
                if parent:
                    above = next(n for n, j in enumerate(joints) if j[0] == parent)
                    document["nodes"][above + 1].setdefault("children", []).append(number + 1)
                back.append((1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, *(-x for x in place), 1))
            document["nodes"][0]["skin"] = 0
            document["scenes"][0]["nodes"].append(1)
            document["skins"] = [{"joints": [n + 1 for n in range(len(joints))],
                                  "inverseBindMatrices": accessor(back, "MAT4", 5126, "f")}]
            document["animations"] = []
            for clip, times, channels in clips:
                when = accessor([(t,) for t in times], "SCALAR", 5126, "f", True)
                samplers, targets = [], []
                for (joint, path_name), values in channels.items():
                    kind = "VEC4" if path_name == "rotation" else "VEC3"
                    samplers.append({"input": when, "interpolation": "LINEAR",
                                     "output": accessor(values, kind, 5126, "f")})
                    node = next(n for n, j in enumerate(joints) if j[0] == joint) + 1
                    targets.append({"sampler": len(samplers) - 1,
                                    "target": {"node": node, "path": path_name}})
                document["animations"].append(
                    {"name": clip, "samplers": samplers, "channels": targets})
        while len(data) % 4:
            data.append(0)
        document.update({"buffers": [{"byteLength": len(data)}], "bufferViews": views,
                         "accessors": accessors})
        text = json.dumps(document, separators=(",", ":")).encode()
        text += b" " * (-len(text) % 4)
        length = 12 + 8 + len(text) + 8 + len(data)
        path.write_bytes(struct.pack("<4sII", b"glTF", 2, length)
                         + struct.pack("<I4s", len(text), b"JSON") + text
                         + struct.pack("<I4s", len(data), b"BIN\0") + bytes(data))


def floor(dice):
    """24 by 24 metres of tiles, the top half a metre above the middle."""
    model = Model()
    model.box((0, 0.44, 0), (24, 0.04, 24), DARK, 0.0, faces="Y")
    for x in range(12):
        for z in range(12):
            top = 0.5 - dice.random() * 0.012
            middle = (2 * x - 11, top - 0.05, 2 * z - 11)
            look = dice.choice([STONE, STONE, STONE_LIGHT])
            model.box(middle, (1.97, 0.1, 1.97), look, 0.02, faces="xXYzZ")
    return model


def wall(dice, length, blocks):
    """Three rows of blocks, 3 metres high and half a metre thick."""
    model = Model()
    size = length / blocks
    for row in range(3):
        shift = size / 2 * (row % 2)
        edges = sorted({-length / 2, length / 2}
                       | {-length / 2 + shift + size * n for n in range(1, blocks)})
        for left, right in zip(edges, edges[1:]):
            look = dice.choice([WALL, WALL, WALL_LIGHT])
            model.box(((left + right) / 2, row - 1, 0), (right - left, 1, 0.5), look, 0.04)
    return model


def door():
    model = Model()
    for plank in range(4):
        model.box((plank * 0.5 - 0.75, 0, 0), (0.5, 3, 0.3), WOOD, 0.03)
    for y in (-0.95, 0.95):
        model.box((0, y, 0), (2, 0.22, 0.4), IRON, 0.02)
    model.box((0.7, 0, 0), (0.3, 0.42, 0.4), GOLD, 0.03)
    for side in (-1, 1):
        model.box((0.7, -0.03, side * 0.2), (0.06, 0.16, 0.01), DARK, 0.0)
    return model


def key():
    model = Model()
    model.ring((0, 0.2, 0), 0.13, 0.045, GOLD)
    model.box((0, -0.12, 0), (0.08, 0.42, 0.08), GOLD, 0.02)
    model.box((0.09, -0.28, 0), (0.12, 0.07, 0.06), GOLD, 0.015)
    model.box((0.075, -0.16, 0), (0.09, 0.06, 0.06), GOLD, 0.015)
    return model


JOINTS = [("hips", None, (0, -0.05, 0)), ("chest", "hips", (0, 0.08, 0)),
          ("head", "chest", (0, 0.5, 0)), ("arm.l", "chest", (-0.29, 0.42, 0)),
          ("arm.r", "chest", (0.29, 0.42, 0)), ("leg.l", "hips", (-0.12, -0.08, 0)),
          ("leg.r", "hips", (0.12, -0.08, 0))]


def figure(shirt, trousers, helmet=None):
    """A person of 1.8 metres around the origin."""
    model = Model()
    joint = {name: number for number, (name, _, _) in enumerate(JOINTS)}
    model.box((0, -0.02, 0), (0.38, 0.2, 0.25), trousers, 0.04, joint["hips"])
    model.box((0, 0.28, 0), (0.46, 0.44, 0.28), shirt, 0.07, joint["chest"])
    model.ball((0, 0.68, 0), (0.17, 0.21, 0.18), SKIN, joint["head"])
    for side in (-1, 1):
        model.ball((side * 0.07, 0.7, -0.155), (0.03, 0.035, 0.03), DARK, joint["head"])
        end = "l" if side < 0 else "r"
        model.box((side * 0.29, 0.2, 0), (0.12, 0.52, 0.14), shirt, 0.04, joint[f"arm.{end}"])
        model.ball((side * 0.29, -0.09, 0), (0.065, 0.075, 0.07), SKIN, joint[f"arm.{end}"])
        model.box((side * 0.12, -0.44, 0), (0.16, 0.72, 0.18), trousers, 0.04,
                  joint[f"leg.{end}"])
        model.box((side * 0.12, -0.85, -0.05), (0.17, 0.1, 0.3), DARK, 0.03, joint[f"leg.{end}"])
    if helmet:
        model.ball((0, 0.76, 0.01), (0.2, 0.17, 0.21), helmet, joint["head"])
        model.box((0, 0.93, 0.02), (0.05, 0.08, 0.3), RED, 0.015, joint["head"])
    else:
        model.ball((0, 0.76, 0.03), (0.185, 0.15, 0.185), DARK, joint["head"])
    return model


def swing(degrees, axis=0):
    half = math.radians(degrees) / 2
    out = [0.0, 0.0, 0.0, math.cos(half)]
    out[axis] = math.sin(half)
    return tuple(out)


def clips():
    out = []
    steps = 16
    for name, seconds, leg, arm, bob in (("idle", 2.4, 0, 3, 0.008), ("walk", 0.72, 34, 28, 0.03)):
        times = [seconds * n / steps for n in range(steps + 1)]
        waves = [math.sin(math.tau * n / steps) for n in range(steps + 1)]
        # Twice up and down in one round while walking, once while breathing.
        beats = 2 if leg else 1
        lift = [math.cos(math.tau * beats * n / steps) for n in range(steps + 1)]
        channels = {
            ("hips", "translation"): [(0, -0.05 - bob * (1 + x) / 2, 0) for x in lift],
            ("arm.l", "rotation"): [swing(-arm * w) for w in waves],
            ("arm.r", "rotation"): [swing(arm * w) for w in waves],
            ("chest", "rotation"): [swing(4 * w if leg else 0, 1) for w in waves],
        }
        if leg:
            channels["leg.l", "rotation"] = [swing(leg * w) for w in waves]
            channels["leg.r", "rotation"] = [swing(-leg * w) for w in waves]
        out.append((name, times, channels))
    return out


def main():
    target = Path(__file__).parent / "models"
    target.mkdir(exist_ok=True)
    dice = random.Random(7)
    floor(dice).save(target / "floor.glb")
    wall(dice, 24, 10).save(target / "wall.glb")
    wall(dice, 11, 5).save(target / "gate_wall.glb")
    door().save(target / "door.glb")
    key().save(target / "key.glb")
    figure(BLUE, NAVY).save(target / "player.glb", JOINTS, clips())
    figure(RED, NAVY, STEEL).save(target / "guard.glb", JOINTS, clips())


if __name__ == "__main__":
    main()
