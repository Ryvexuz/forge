"""What make_models.py builds with: shapes that write themselves into a glTF file.

Everything is said in the space of the whole model, in metres, +Y up and facing -Z. `Model.on` picks
the part that the next shapes belong to, and `Model.at` turns and moves them. Parts are nodes that
clips move. With `skinned` they are the joints of one skin instead.
"""

import json
import math
import struct

import numpy as np


def vec(*v):
    return np.array(v[0] if len(v) == 1 else v, float)


def unit(v):
    v = np.asarray(v, float)
    return v / max(np.linalg.norm(v), 1e-12)


def turn(x=0, y=0, z=0):
    """Degrees around x, then y, then z."""
    a, b, c = np.radians([x, y, z])
    rx = np.array([[1, 0, 0], [0, math.cos(a), -math.sin(a)], [0, math.sin(a), math.cos(a)]])
    ry = np.array([[math.cos(b), 0, math.sin(b)], [0, 1, 0], [-math.sin(b), 0, math.cos(b)]])
    rz = np.array([[math.cos(c), -math.sin(c), 0], [math.sin(c), math.cos(c), 0], [0, 0, 1]])
    return rz @ ry @ rx


def quaternion(m):
    w = math.sqrt(max(0, 1 + m[0, 0] + m[1, 1] + m[2, 2])) / 2
    x = math.sqrt(max(0, 1 + m[0, 0] - m[1, 1] - m[2, 2])) / 2
    y = math.sqrt(max(0, 1 - m[0, 0] + m[1, 1] - m[2, 2])) / 2
    z = math.sqrt(max(0, 1 - m[0, 0] - m[1, 1] + m[2, 2])) / 2
    x = math.copysign(x, m[2, 1] - m[1, 2])
    y = math.copysign(y, m[0, 2] - m[2, 0])
    z = math.copysign(z, m[1, 0] - m[0, 1])
    return np.array([x, y, z, w])


def frame(axis):
    """Two directions across an axis."""
    axis = unit(axis)
    side = vec(1, 0, 0) if abs(axis[0]) < 0.9 else vec(0, 0, 1)
    u = unit(np.cross(axis, side))
    return u, np.cross(axis, u)


class Look:
    """A material. `picture` names a set of textures, `tile` is how many metres one covers."""

    def __init__(self, name, color=(1, 1, 1), rough=1.0, metal=0.0, picture=None, tile=1.0,
                 glow=None, strength=1.0, glow_picture=None, coat=None):
        self.name, self.color, self.rough, self.metal = name, color, rough, metal
        self.picture, self.tile, self.glow, self.strength = picture, tile, glow, strength
        self.glow_picture, self.coat = glow_picture, coat


class Model:
    def __init__(self, skinned=False):
        self.skinned = skinned
        self.nodes = []                 # name, parent, place in the model
        self.parts = {}                 # (node, look name): lists of arrays
        self.looks = {}
        self.current = None
        self.turned, self.moved = np.eye(3), np.zeros(3)
        self.tint = (1.0, 1.0, 1.0)
        self.shade = None               # points to brightness
        self.weigh = None               # points to joints and weights
        self.clips = []

    # Parts and places

    def node(self, name, parent=None, at=(0, 0, 0)):
        self.nodes.append((name, parent, vec(at)))
        self.current = name
        return name

    def on(self, name):
        assert any(n[0] == name for n in self.nodes), name
        self.current = name

    def place(self, name):
        return next(n[2] for n in self.nodes if n[0] == name)

    def at(self, moved=(0, 0, 0), turned=None):
        """Use as `with`: shapes inside start at `moved` and are turned."""
        return Placed(self, vec(moved), np.eye(3) if turned is None else turned)

    def add(self, points, normals, uv, faces, look, tint=None):
        points, normals = np.asarray(points, float), np.asarray(normals, float)
        faces = np.asarray(faces, int).reshape(-1, 3)
        a, b, c = (points[faces[:, k]] for k in range(3))
        flat = np.cross(b - a, c - a)
        real = np.linalg.norm(flat, axis=1) > 1e-10
        faces, flat = faces[real], flat[real]
        wrong = (flat * normals[faces].sum(1)).sum(1) < 0
        faces[wrong] = faces[wrong][:, ::-1]
        points = points @ self.turned.T + self.moved
        normals = normals @ self.turned.T
        normals = normals / np.maximum(np.linalg.norm(normals, axis=1, keepdims=True), 1e-9)
        # One colour, or one for each point.
        color = np.broadcast_to(np.asarray(self.tint if tint is None else tint, float), (len(points), 3))
        if self.shade:
            color = color * np.asarray(self.shade(points)).reshape(-1, 1)
        if self.current is None:
            self.node("body")
        self.looks[look.name] = look
        part = self.parts.setdefault((self.current, look.name), [[], [], [], [], [], [], []])
        first = sum(len(p) for p in part[0])
        for values, new in zip(part, (points, normals, np.asarray(uv, float), color, faces + first)):
            values.append(new)
        if self.skinned:
            if self.weigh:
                joints, weights = self.weigh(points)
            else:
                number = [n[0] for n in self.nodes].index(self.current)
                joints = np.tile([number, 0, 0, 0], (len(points), 1))
                weights = np.tile([1.0, 0, 0, 0], (len(points), 1))
            part[5].append(joints)
            part[6].append(weights)

    # Shapes

    def box(self, middle, size, look, bevel=0.02, faces="xXyYzZ", along=None):
        """A box whose edges look rounded. `along` is the axis that the picture's grain follows."""
        middle, half = vec(middle), vec(size) / 2
        bevel = min(bevel, half.min() * 0.95)
        inner = half - bevel
        along = int(np.argmax(half)) if along is None else along
        points, normals, uv, sides = [], [], [], {}
        for axis in range(3):
            for sign in (-1, 1):
                u, v = [k for k in range(3) if k != axis]
                if v == along or (u != along and u == 1):
                    u, v = v, u
                for s in ((-1, -1), (1, -1), (1, 1), (-1, 1)):
                    at = np.zeros(3)
                    at[axis], at[u], at[v] = sign * half[axis], s[0] * inner[u], s[1] * inner[v]
                    key = np.zeros(3, int)
                    key[axis], key[u], key[v] = sign, s[0], s[1]
                    sides[axis, tuple(key)] = len(points)
                    points.append(middle + at)
                    normals.append(np.eye(3)[axis] * sign)
                    uv.append(((middle + at)[u] / look.tile, -(middle + at)[v] / look.tile))
        tris = []

        def quad(ids):
            tris.extend([(ids[0], ids[1], ids[2]), (ids[0], ids[2], ids[3])])
        shown = {("xyz".index(f.lower()), 1 if f.isupper() else -1) for f in faces}
        for axis in range(3):
            for sign in (-1, 1):
                if (axis, sign) in shown:
                    first = sorted(i for (a, k), i in sides.items() if a == axis and k[axis] == sign)
                    quad(first)
        if bevel > 0:
            for a in range(3):
                b, c = (a + 1) % 3, (a + 2) % 3
                for sa in (-1, 1):
                    for sb in (-1, 1):
                        if (a, sa) not in shown or (b, sb) not in shown:
                            continue
                        ids = []
                        for flat, end in ((a, -1), (a, 1), (b, 1), (b, -1)):
                            key = [0, 0, 0]
                            key[a], key[b], key[c] = sa, sb, end
                            ids.append(sides[flat, tuple(key)])
                        quad(ids)
            for key in np.ndindex(2, 2, 2):
                key = tuple(2 * k - 1 for k in key)
                if all((k, key[k]) in shown for k in range(3)):
                    tris.append(tuple(sides[k, key] for k in range(3)))
        self.add(points, normals, uv, tris, look)

    def lathe(self, profile, look, sides=24, start=(0, 0, 0), axis=(0, 1, 0), arc=(0, 360),
              smooth=40):
        """Turns a line of (radius, height) around an axis. Corners sharper than `smooth` stay."""
        profile = np.asarray(profile, float)
        axis, start = unit(axis), vec(start)
        u, v = frame(axis)
        lo, hi = np.radians(arc)
        angles = np.linspace(lo, hi, sides + 1)
        out = np.cos(angles)[:, None] * u + np.sin(angles)[:, None] * v
        steps = np.diff(profile, axis=0)
        length = np.linalg.norm(steps, axis=1)
        keep = length > 1e-9
        flat = np.stack([steps[:, 1], -steps[:, 0]], 1) / np.maximum(length, 1e-9)[:, None]
        around = max(1, round((hi - lo) * profile[:, 0].max() / look.tile))
        points, normals, uv, tris = [], [], [], []
        far = np.concatenate([[0], np.cumsum(length)])
        for k in range(len(steps)):
            if not keep[k]:
                continue
            ends = []
            for end, other in ((k, k - 1), (k + 1, k + 1)):
                n = flat[k]
                if 0 <= other < len(steps) and keep[other]:
                    if flat[k] @ flat[other] > math.cos(math.radians(smooth)):
                        n = unit(flat[k] + flat[other])
                ends.append(n)
            first = sum(len(p) for p in points)
            for end, n in ((k, ends[0]), (k + 1, ends[1])):
                r, y = profile[end]
                points.append(start + out * r + axis * y)
                normals.append(out * n[0] + axis * n[1])
                uv.append(np.stack([angles / (hi - lo) * around,
                                    np.full(sides + 1, -far[end] / look.tile)], 1))
            for s in range(sides):
                a, b = first + s, first + s + sides + 1
                tris += [(a, a + 1, b + 1), (a, b + 1, b)]
        self.add(np.concatenate(points), np.concatenate(normals), np.concatenate(uv), tris, look)

    def cylinder(self, start, end, radius, look, sides=16, top=None, bevel=0.0, caps=(True, True)):
        """From one point to another. `top` is another radius at the end."""
        start, end = vec(start), vec(end)
        tall = np.linalg.norm(end - start)
        top = radius if top is None else top
        line = [(radius, 0), (top, tall)]
        if bevel:
            line = [(radius - bevel, 0), (radius, bevel), (top, tall - bevel), (top - bevel, tall)]
        line = ([(0, 0)] if caps[0] else []) + line + ([(0, tall)] if caps[1] else [])
        self.lathe(line, look, sides, start, end - start)

    def ball(self, middle, radii, look, sides=16, rings=8, part=(0, 180)):
        radii = np.broadcast_to(np.asarray(radii, float), 3)
        down = np.radians(np.linspace(part[0], part[1], rings + 1))
        around = np.linspace(0, math.tau, sides + 1)
        n = np.stack([np.outer(np.sin(down), np.cos(around)),
                      np.repeat(np.cos(down)[:, None], sides + 1, 1),
                      np.outer(np.sin(down), np.sin(around))], -1)
        points = vec(middle) + n * radii
        uv = np.stack(np.meshgrid(around / math.tau * max(1, round(math.tau * radii[0] / look.tile)),
                                  down * radii[1] / look.tile), -1)
        tris = []
        for r in range(rings):
            for c in range(sides):
                a, b = r * (sides + 1) + c, (r + 1) * (sides + 1) + c
                tris += [(a, a + 1, b + 1), (a, b + 1, b)]
        self.add(points.reshape(-1, 3), (n / radii).reshape(-1, 3), uv.reshape(-1, 2), tris, look)

    def tube(self, line, radius, look, sides=10, caps=True):
        """Along a line of points. `radius` is one number or one for each point."""
        line = np.asarray(line, float)
        radius = np.broadcast_to(np.asarray(radius, float), len(line))
        ways = np.gradient(line, axis=0)
        ways /= np.maximum(np.linalg.norm(ways, axis=1, keepdims=True), 1e-9)
        u, _ = frame(ways[0])
        far = np.concatenate([[0], np.cumsum(np.linalg.norm(np.diff(line, axis=0), axis=1))])
        angles = np.linspace(0, math.tau, sides + 1)
        around = max(1, round(math.tau * radius.max() / look.tile))
        slope = np.gradient(radius, far)
        points, normals, uv = [], [], []
        for k, way in enumerate(ways):
            u = unit(u - way * (u @ way))
            out = np.cos(angles)[:, None] * u + np.sin(angles)[:, None] * np.cross(way, u)
            points.append(line[k] + out * radius[k])
            normals.append(out - way * slope[k])
            uv.append(np.stack([np.full(sides + 1, far[k] / look.tile), angles / math.tau * around], 1))
        tris = []
        for k in range(len(line) - 1):
            for s in range(sides):
                a, b = k * (sides + 1) + s, (k + 1) * (sides + 1) + s
                tris += [(a, a + 1, b + 1), (a, b + 1, b)]
        self.add(np.concatenate(points), np.concatenate(normals), np.concatenate(uv), tris, look)
        if caps:
            for k, sign in ((0, -1), (-1, 1)):
                if radius[k] < 1e-4:
                    continue
                ring = points[k][:-1]
                flat = np.tile(ways[k] * sign, (sides, 1))
                self.add(ring, flat, (ring[:, :2]) / look.tile,
                         [(0, s, s + 1) for s in range(1, sides - 1)], look)

    def pipe(self, corners, radius, look, bend=None, sides=10, flange=None):
        """A pipe with round bends. With `flange` (a look) its ends and long parts have rings."""
        corners = [vec(c) for c in corners]
        bend = bend or radius * 2.5
        line = [corners[0]]
        for a, b, c in zip(corners, corners[1:], corners[2:]):
            into, out = unit(b - a), unit(c - b)
            for s in np.linspace(0, 1, 6):
                p, q = b - into * bend * (1 - s), b + out * bend * s
                line.append(p * (1 - s) + q * s)
        line.append(corners[-1])
        self.tube(line, radius, look, sides)
        if flange:
            for a, b in zip(corners, corners[1:]):
                way, far = unit(b - a), np.linalg.norm(b - a)
                for s in (bend * 1.05, far - bend * 1.05) if far > 3 * bend else (far / 2,):
                    middle = a + way * s
                    thick = radius * 0.28
                    self.cylinder(middle - way * thick, middle + way * thick, radius * 1.4, flange, sides)

    def ring(self, middle, axis, radius, thick, look, sides=24, around=8):
        line = [(radius + thick * math.cos(a), thick * math.sin(a))
                for a in np.linspace(0, math.tau, around + 1)]
        self.lathe(line, look, sides, middle, axis, smooth=80)

    def prism(self, outline, start, u, v, depth, look, smooth=False):
        """A flat outline in the plane of u and v, made thick. It may be hollow on its sides."""
        outline = np.asarray(outline, float)
        if np.sum(outline[:, 0] * np.roll(outline[:, 1], -1) - np.roll(outline[:, 0], -1) * outline[:, 1]) < 0:
            outline = outline[::-1]
        u, v = vec(u), vec(v)
        w = unit(np.cross(u, v))
        start = vec(start)
        flat = start + outline[:, :1] * u + outline[:, 1:] * v
        tris = cut_ears(outline)
        for side in (-1, 1):
            points = flat + w * depth / 2 * side
            self.add(points, np.tile(w * side, (len(points), 1)), outline * [1, -1] / look.tile, tris, look)
        count = len(outline)
        edges = np.roll(outline, -1, 0) - outline
        out = np.stack([edges[:, 1], -edges[:, 0]], 1)
        out /= np.maximum(np.linalg.norm(out, axis=1, keepdims=True), 1e-9)
        far = 0.0
        for k in range(count):
            other = (k + 1) % count
            one, two = out[k], out[k]
            if smooth:
                one, two = unit(out[k] + out[k - 1]), unit(out[k] + out[other])
            points = [flat[k] - w * depth / 2, flat[other] - w * depth / 2,
                      flat[other] + w * depth / 2, flat[k] + w * depth / 2]
            normals = [one[0] * u + one[1] * v, two[0] * u + two[1] * v]
            wide = np.linalg.norm(edges[k])
            uv = np.array([(far, 0), (far + wide, 0), (far + wide, depth), (far, depth)]) / look.tile
            self.add(points, [normals[0], normals[1], normals[1], normals[0]], uv, [(0, 1, 2), (0, 2, 3)],
                     look)
            far += wide

    def gear(self, middle, axis, radius, teeth, depth, look, hole=0.35, tooth=0.16):
        """A wheel with teeth, spokes left out of holes by an inner disc that is thinner."""
        u, v = frame(axis)
        line = []
        for k in range(teeth):
            a = math.tau * k / teeth
            for share, r in ((-0.27, 1 - tooth), (-0.15, 1), (0.15, 1), (0.27, 1 - tooth)):
                b = a + share * math.tau / teeth
                line.append((r * radius * math.cos(b), r * radius * math.sin(b)))
        self.prism(line, middle, u, v, depth, look)
        middle, axis = vec(middle), unit(axis)
        r = radius * hole
        for side in (-1, 1):
            self.lathe([(r, 0), (r, depth * 0.28), (r * 0.75, depth * 0.36), (0, depth * 0.36)], look, 12,
                       middle + axis * side * depth / 2, axis * side)

    def rivets(self, places, normal, radius, look):
        for place in places:
            self.lathe([(radius, 0), (radius * 0.8, radius * 0.5), (0, radius * 0.72)], look, 6, place,
                       normal, smooth=70)

    def rivet_ring(self, middle, axis, radius, count, size, look, outwards=True):
        """Rivets around something round, on its side or on its flat end."""
        u, v = frame(axis)
        for k in range(count):
            a = math.tau * k / count
            out = u * math.cos(a) + v * math.sin(a)
            self.rivets([vec(middle) + out * radius], out if outwards else axis, size, look)

    # Clips

    def clip(self, name, seconds, moves, keys=None, fps=24):
        """`moves` has for each part a function from 0..1 to a table with `turn` (degrees around x,
        y, z), `move` (metres) and `size`."""
        keys = keys or max(2, round(seconds * fps)) + 1
        shares = np.linspace(0, 1, keys)
        self.clips.append((name, shares * seconds, {
            part: [move(s) for s in shares] for part, move in moves.items()}))

    # The file

    def save(self, path):
        data = bytearray()
        views, accessors = [], []

        def store(rows, kind, code, component, bounds=False, target=None):
            while len(data) % 4:
                data.append(0)
            raw = np.ascontiguousarray(rows).astype(code)
            views.append({"buffer": 0, "byteOffset": len(data), "byteLength": raw.nbytes})
            if target:
                views[-1]["target"] = target
            data.extend(raw.tobytes())
            entry = {"bufferView": len(views) - 1, "componentType": component, "count": len(raw),
                     "type": kind}
            if bounds:
                flat = raw.reshape(len(raw), -1)
                entry["min"] = [float(x) for x in flat.min(0)]
                entry["max"] = [float(x) for x in flat.max(0)]
            accessors.append(entry)
            return len(accessors) - 1

        images, textures, materials, numbers = [], [], [], {}

        def picture(file):
            if file not in images:
                images.append(file)
                textures.append({"source": len(images) - 1, "sampler": 0})
            return {"index": images.index(file)}

        for look in self.looks.values():
            numbers[look.name] = len(materials)
            base = {"baseColorFactor": [*look.color, 1.0], "roughnessFactor": look.rough,
                    "metallicFactor": look.metal}
            out = {"name": look.name, "pbrMetallicRoughness": base}
            if look.picture:
                base["baseColorTexture"] = picture(f"{look.picture}_color.jpg")
                base["metallicRoughnessTexture"] = picture(f"{look.picture}_rough.jpg")
                out["occlusionTexture"] = picture(f"{look.picture}_rough.jpg")
                out["normalTexture"] = picture(f"{look.picture}_normal.jpg")
            if look.glow:
                out["emissiveFactor"] = list(look.glow)
                if look.glow_picture:
                    out["emissiveTexture"] = picture(look.glow_picture)
                if look.strength != 1:
                    out["extensions"] = {"KHR_materials_emissive_strength":
                                         {"emissiveStrength": look.strength}}
            if look.coat:
                out.setdefault("extensions", {})["KHR_materials_clearcoat"] = {
                    "clearcoatFactor": look.coat, "clearcoatRoughnessFactor": 0.2}
            materials.append(out)

        names = [n[0] for n in self.nodes]
        nodes, meshes = [], []
        for name, parent, place in self.nodes:
            origin = self.place(parent) if parent else np.zeros(3)
            nodes.append({"name": name, "translation": [float(x) for x in place - origin]})
        for number, (_, parent, _) in enumerate(self.nodes):
            if parent:
                nodes[names.index(parent)].setdefault("children", []).append(number)

        def primitive(part, look, origin):
            points, normals, uv, color, faces = (np.concatenate(part[k]) for k in range(5))
            attributes = {
                "POSITION": store(points - origin, "VEC3", "<f4", 5126, True, 34962),
                "NORMAL": store(normals, "VEC3", "<f4", 5126, False, 34962)}
            if self.looks[look].picture:
                attributes["TEXCOORD_0"] = store(uv, "VEC2", "<f4", 5126, False, 34962)
            if np.abs(color - 1).max() > 1e-3:
                full = np.concatenate([np.clip(color, 0, 1), np.ones((len(color), 1))], 1)
                attributes["COLOR_0"] = store(full * 255 + 0.5, "VEC4", "u1", 5121, False, 34962)
                accessors[-1]["normalized"] = True
            if self.skinned:
                attributes["JOINTS_0"] = store(np.concatenate(part[5]), "VEC4", "u1", 5121, False, 34962)
                attributes["WEIGHTS_0"] = store(np.concatenate(part[6]), "VEC4", "<f4", 5126, False, 34962)
            wide = len(points) > 65535
            return {"attributes": attributes, "material": numbers[look], "indices": store(
                faces.reshape(-1), "SCALAR", "<u4" if wide else "<u2", 5125 if wide else 5123, False, 34963)}

        document = {"asset": {"version": "2.0", "generator": "make_models.py"}, "scene": 0,
                    "scenes": [{"nodes": [n for n, node in enumerate(self.nodes) if not node[1]]}]}
        if self.skinned:
            together = {}
            for (_, look), part in self.parts.items():
                whole = together.setdefault(look, [[] for _ in range(7)])
                first = sum(len(p) for p in whole[0])
                for k in range(7):
                    whole[k] += [p + first for p in part[4]] if k == 4 else part[k]
                # Each list in a part counts from its own start.
            meshes.append({"name": "figure", "primitives": [
                primitive(part, look, np.zeros(3)) for look, part in together.items()]})
            nodes.append({"name": "figure", "mesh": 0, "skin": 0})
            document["scenes"][0]["nodes"].append(len(nodes) - 1)
            back = np.tile(np.eye(4), (len(names), 1, 1))
            back[:, 3, :3] = [-n[2] for n in self.nodes]
            document["skins"] = [{"joints": list(range(len(names))), "inverseBindMatrices":
                                  store(back.reshape(-1, 16), "MAT4", "<f4", 5126)}]
        else:
            for number, (name, _, place) in enumerate(self.nodes):
                own = [(look, part) for (node, look), part in self.parts.items() if node == name]
                if own:
                    meshes.append({"name": name, "primitives": [primitive(p, k, place) for k, p in own]})
                    nodes[number]["mesh"] = len(meshes) - 1
        document.update({"nodes": nodes, "meshes": meshes, "materials": materials})
        if images:
            document["samplers"] = [{"magFilter": 9729, "minFilter": 9987}]
            document["textures"] = textures
            document["images"] = [{"uri": f"../textures/{file}"} for file in images]
        if any("extensions" in m for m in materials):
            used = {key for m in materials for key in m.get("extensions", {})}
            document["extensionsUsed"] = sorted(used)
        if self.clips:
            document["animations"] = []
        for name, times, moves in self.clips:
            when = store(times.reshape(-1, 1), "SCALAR", "<f4", 5126, True)
            samplers, channels = [], []
            for part, states in moves.items():
                rest = np.array(nodes[names.index(part)]["translation"])
                for key, target, kind in (("turn", "rotation", "VEC4"), ("move", "translation", "VEC3"),
                                          ("size", "scale", "VEC3")):
                    if key not in states[0]:
                        continue
                    if key == "turn":
                        rows = [quaternion(turn(*s[key])) for s in states]
                        for k in range(1, len(rows)):
                            if rows[k] @ rows[k - 1] < 0:
                                rows[k] = -rows[k]
                    elif key == "move":
                        rows = [rest + vec(s[key]) for s in states]
                    else:
                        rows = [np.broadcast_to(np.asarray(s[key], float), 3) for s in states]
                    samplers.append({"input": when, "interpolation": "LINEAR",
                                     "output": store(np.array(rows), kind, "<f4", 5126)})
                    channels.append({"sampler": len(samplers) - 1,
                                     "target": {"node": names.index(part), "path": target}})
            document["animations"].append({"name": name, "samplers": samplers, "channels": channels})
        while len(data) % 4:
            data.append(0)
        document.update({"buffers": [{"byteLength": len(data)}], "bufferViews": views,
                         "accessors": accessors})
        text = json.dumps(document, separators=(",", ":")).encode()
        text += b" " * (-len(text) % 4)
        path.write_bytes(struct.pack("<4sII", b"glTF", 2, 28 + len(text) + len(data))
                         + struct.pack("<I4s", len(text), b"JSON") + text
                         + struct.pack("<I4s", len(data), b"BIN\0") + bytes(data))
        return sum(len(f) for part in self.parts.values() for f in part[4])


class Placed:
    def __init__(self, model, moved, turned):
        self.model, self.moved, self.turned = model, moved, turned

    def __enter__(self):
        m = self.model
        self.before = m.turned, m.moved
        m.moved = m.turned @ self.moved + m.moved
        m.turned = m.turned @ self.turned

    def __exit__(self, *_):
        self.model.turned, self.model.moved = self.before


def cut_ears(outline):
    """Triangles of an outline that goes left around and does not cross itself."""
    left = list(range(len(outline)))
    out = []

    def cross(a, b, c):
        return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    while len(left) > 3:
        for k in range(len(left)):
            i, j, l = left[k - 1], left[k], left[(k + 1) % len(left)]
            a, b, c = outline[i], outline[j], outline[l]
            if cross(a, b, c) <= 1e-12:
                continue
            inside = any(min(cross(a, b, outline[p]), cross(b, c, outline[p]), cross(c, a, outline[p])) >= 0
                         for p in left if p not in (i, j, l))
            if not inside:
                out.append((i, j, l))
                left.pop(k)
                break
        else:
            left.pop(0)
    return out + [tuple(left)]
