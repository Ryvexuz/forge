#!/usr/bin/env python3
"""Grows the trees, bushes and flowers of this example from numbers, and lays the leaves and bark in
`scans/` on them. Every plant has its foot at the origin and +Y up. Needs numpy and Pillow.
"""

import io
import json
import struct
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).parent
UP = np.array([0.0, 1.0, 0.0])


def unit(v):
    v = np.asarray(v, float)
    return v / max(np.linalg.norm(v), 1e-9)


def across(v):
    """Two directions square to one, and to each other."""
    side = unit(np.cross(v, [1, 0, 0] if abs(v[0]) < 0.8 else [0, 0, 1]))
    return side, np.cross(v, side)


def faced(way, normal):
    """The side of a card along `way` that turns its face to `normal` as far as it can."""
    side = np.cross(way, normal)
    return unit(side) if np.linalg.norm(side) > 0.05 else across(way)[0]


def turned(v, axis, angle):
    s, c = np.sin(angle), np.cos(angle)
    return v * c + np.cross(axis, v) * s + axis * np.dot(axis, v) * (1 - c)


# ---- Pictures -----------------------------------------------------------------------------------


def smooth_noise(rng, size, cells):
    """Noise from -1 to 1 that repeats. `size` and `cells` are down and across."""
    grid = rng.uniform(-1, 1, cells)
    axes = [np.arange(n) / n * c for n, c in zip(size, cells)]
    low = [a.astype(int) for a in axes]
    part = [(a - l) * (a - l) * (3 - 2 * (a - l)) for a, l in zip(axes, low)]
    pick = lambda dy, dx: grid[np.ix_((low[0] + dy) % cells[0], (low[1] + dx) % cells[1])]
    fy, fx = part[0][:, None], part[1][None, :]
    return (pick(0, 0) * (1 - fx) + pick(0, 1) * fx) * (1 - fy) + (pick(1, 0) * (1 - fx) + pick(1, 1) * fx) * fy


def relief(height, strength):
    dx = (np.roll(height, -1, 1) - np.roll(height, 1, 1)) * strength
    dy = (np.roll(height, -1, 0) - np.roll(height, 1, 0)) * strength
    n = np.stack([-dx, dy, np.ones_like(height)], -1)
    n /= np.linalg.norm(n, axis=-1, keepdims=True)
    return Image.fromarray(((n * 0.5 + 0.5) * 255).round().astype(np.uint8))


def painted(height, dark, light):
    t = np.clip(height, 0, 1)[..., None]
    return Image.fromarray((np.array(dark) * (1 - t) + np.array(light) * t).round().astype(np.uint8))


def scan(name):
    """The colours and the relief of a surface."""
    return tuple(Image.open(HERE / "scans" / f"{name}{end}.jpg").convert("RGB") for end in ("", "_normal"))


def spread(image, turns=24):
    """Gives clear pixels the colour beside them, so that smaller sizes have no dark rims."""
    rgba = np.asarray(image).astype(float)
    color, alpha = rgba[..., :3] * (rgba[..., 3:] > 0), (rgba[..., 3:] > 0).astype(float)
    for _ in range(turns):
        near = sum(np.roll(color, s, a) for s in (1, -1) for a in (0, 1))
        count = sum(np.roll(alpha, s, a) for s in (1, -1) for a in (0, 1))
        new = (alpha == 0) & (count > 0)
        color = np.where(new, near / np.maximum(count, 1), color)
        alpha = np.maximum(alpha, new)
    return Image.fromarray(np.concatenate([color, rgba[..., 3:]], -1).round().astype(np.uint8), "RGBA")


def leaf_shape(at, turn, length, width):
    points = []
    for i in range(13):
        t = i / 12
        points.append((t * length, np.sin(np.pi * t**0.8) * width * 0.5))
    points += [(x, -y) for x, y in reversed(points[1:-1])]
    s, c = np.sin(turn), np.cos(turn)
    return [(at[0] + x * c - y * s, at[1] + x * s + y * c) for x, y in points]


class Twigs:
    """A picture of leaves over each other, with their relief."""

    def __init__(self, name, width, height):
        sheet = Image.open(HERE / "scans" / f"{name}.png")
        bumps = Image.open(HERE / "scans" / f"{name}_normal.jpg").convert("RGB")
        side = sheet.height
        boxes = [(x, 0, x + side, side) for x in range(0, sheet.width, side)]
        self.kinds = [(sheet.crop(box), bumps.crop(box)) for box in boxes]
        self.feet = [self.foot(np.asarray(sheet.crop(box))[..., 3] > 127) for box in boxes]
        self.color = Image.new("RGBA", (width, height))
        self.bumps = Image.new("RGB", (width, height), (128, 128, 255))

    @staticmethod
    def foot(there):
        """Where the stalk ends: at the bottom of a leaf, and at the right of a branch, which is wider than high."""
        rows, columns = np.nonzero(there)
        if np.ptp(columns) > np.ptp(rows) * 1.5:
            end = columns > columns.max() - 5
        else:
            end = rows > rows.max() - 5
        return columns[end].mean() / there.shape[1], rows[end].mean() / there.shape[0]

    def limb(self, points, width, color):
        ImageDraw.Draw(self.color).line(points, fill=(*color, 255), width=width, joint="curve")

    def lay(self, kind, foot, turn, length, shade, lean):
        """One leaf with its foot here, turned against the clock. `lean` tilts it out of the picture."""
        kind %= len(self.kinds)
        color, bumps = self.kinds[kind]
        size = max(4, round(length))
        color, bumps = (im.resize((size, size), Image.LANCZOS) for im in (color, bumps))
        # The foot in the middle of a square that has room for every turn.
        room = Image.new("RGBA", (2 * size, 2 * size))
        rough = Image.new("RGB", room.size, (128, 128, 255))
        corner = tuple(round(size - s * size) for s in self.feet[kind])
        room.paste(color, corner)
        rough.paste(bumps, corner)
        degrees = np.degrees(turn)
        room, rough = (im.rotate(degrees, Image.BICUBIC) for im in (room, rough))
        n = np.asarray(rough, float) / 127.5 - 1
        s, c = np.sin(turn), np.cos(turn)
        n = np.stack([n[..., 0] * c - n[..., 1] * s + lean[0], n[..., 0] * s + n[..., 1] * c + lean[1], n[..., 2]], -1)
        n /= np.maximum(np.linalg.norm(n, axis=-1, keepdims=True), 1e-6)
        rough = Image.fromarray(((n * 0.5 + 0.5) * 255).round().astype(np.uint8))
        pixels = np.asarray(room, float) * [*np.broadcast_to(shade, 3), 1]
        room = Image.fromarray(np.clip(pixels, 0, 255).round().astype(np.uint8), "RGBA")
        at = (round(foot[0] - size), round(foot[1] - size))
        mask = room.getchannel("A")
        self.color.alpha_composite(room, tuple(max(a, 0) for a in at), tuple(max(-a, 0) for a in at))
        self.bumps.paste(rough, at, mask)

    def done(self):
        return spread(self.color), self.bumps


def leaves(name, seed, count, length, size=1024):
    """A twig that comes in from the bottom middle, with leaves all over the rest. `length` is that of a leaf."""
    rng = np.random.default_rng(seed)
    twigs = Twigs(name, size, size)
    fork = np.array([size / 2, size * 0.84])
    tips = []
    for i in range(6):
        angle = -np.pi / 2 + (i - 2.5) * 0.45 + rng.normal(0, 0.08)
        tips.append(np.array([size / 2 + np.cos(angle) * size * 0.4, size * 0.62 + np.sin(angle) * size * 0.5]))
    for tip in tips:
        twigs.limb([(size / 2, size), tuple(fork), tuple(tip)], size // 150, (78, 64, 44))
    for i in range(count):
        tip = tips[i % len(tips)]
        t = rng.uniform(0.1, 1.0) ** 0.8
        at = fork + (tip - fork) * t
        ahead = np.arctan2(tip[1] - fork[1], tip[0] - fork[0])
        side = 0.0 if t > 0.96 else rng.choice([-1, 1]) * rng.uniform(0.35, 1.25)
        # Of a leaf that points up, against the clock.
        turn = -(ahead + side) - np.pi / 2
        # Those below lie in the shade of the others. The rest is for the lights to do.
        shade = (0.65 + 0.55 * i / count) * rng.uniform(0.85, 1.15)
        age = rng.normal(0, 0.06)
        twigs.lay(rng.integers(99), at, turn, size * length * rng.uniform(0.75, 1.1),
                  shade * np.array([1 + age, 1, 1 - age]), rng.normal(0, 0.5, 2))
    return twigs.done()


def needles(seed, width=1024):
    """A branch of a fir from the left to the right edge."""
    rng = np.random.default_rng(seed)
    height = width // 2
    twigs = Twigs("fir", width, height)
    middle = height / 2
    twigs.limb([(0, middle), (width * 0.9, middle)], width // 110, (84, 64, 44))
    # They stand apart, as what lies close together looks like one large leaf from some way off.
    parts = [(t + 0.05 * (side > 0), side) for t in np.linspace(0.08, 0.72, 5) for side in (-1, 1)]
    for i, (t, side) in enumerate(parts):
        length = min(width * (0.32 * (1 - t) ** 0.6 + 0.1), middle * 1.2)
        # The scans point left, with their feet at the right.
        turn = np.pi - side * rng.uniform(0.7, 0.95)
        shade = rng.uniform(0.85, 1.2) * (0.9 + 0.25 * i / len(parts))
        twigs.lay(rng.integers(99), (width * t, middle), turn, length, shade, rng.normal(0, 0.2, 2))
    twigs.lay(2, (width * 0.68, middle), np.pi, width * 0.31, 1.05, (0, 0))
    return twigs.done()


def dead_leaves(names, size=512):
    """Leaves as they lie in autumn, four of them, each in a quarter of the picture."""
    sheet, bumps = Image.new("RGBA", (size, size)), Image.new("RGB", (size, size), (128, 128, 255))
    colors = [(150, 96, 48), (128, 84, 50), (176, 128, 60), (112, 74, 46)]
    for i, (name, color) in enumerate(zip(names, colors)):
        kinds = Twigs(name, 4, 4).kinds
        leaf, rough = (im.resize((size // 2, size // 2), Image.LANCZOS) for im in kinds[i % len(kinds)])
        rgba = np.asarray(leaf, float)
        grey = rgba[..., :3].mean(-1, keepdims=True)
        grey = grey / max(grey[rgba[..., 3] > 127].mean(), 1)
        rgba = np.concatenate([np.clip(grey ** 0.8 * color, 0, 255), rgba[..., 3:]], -1)
        at = (i % 2 * size // 2, i // 2 * size // 2)
        sheet.paste(Image.fromarray(rgba.round().astype(np.uint8), "RGBA"), at)
        bumps.paste(rough, at)
    return spread(sheet), bumps


def blossom(size=256):
    image = Image.new("RGBA", (size * 4, size * 4))
    draw = ImageDraw.Draw(image)
    middle = size * 2
    for i in range(9):
        shade = 1.0 - 0.12 * (i % 2)
        color = tuple(int(c * shade) for c in (250, 246, 236))
        draw.polygon(leaf_shape((middle, middle), i * 2 * np.pi / 9, size * 1.9, size * 0.75), fill=(*color, 255))
    r = size * 0.55
    draw.ellipse([middle - r, middle - r, middle + r, middle + r], fill=(240, 186, 40, 255))
    return spread(image.resize((size, size), Image.LANCZOS))


# ---- Shapes -------------------------------------------------------------------------------------


class Plant:
    """Triangles by material."""

    def __init__(self):
        self.looks = []
        self.parts = {}

    def look(self, name, picture, bumps=None, cut=False, rough=0.9, through=0.0, tint=(1, 1, 1)):
        self.looks.append(dict(name=name, picture=picture, bumps=bumps, cut=cut, rough=rough, through=through, tint=tint))
        self.parts[name] = dict(at=[], normal=[], uv=[], shade=[], index=[])
        return name

    def add(self, look, at, normal, uv, shade, index):
        part = self.parts[look]
        first = sum(len(a) for a in part["at"])
        part["at"].append(np.asarray(at, np.float32))
        part["normal"].append(np.asarray(normal, np.float32))
        part["uv"].append(np.asarray(uv, np.float32))
        part["shade"].append(np.asarray(shade, np.float32))
        part["index"].append(np.asarray(index, np.uint32) + first)

    def tube(self, look, points, radii, sides, meters=1.0):
        """A limb through these points. The picture is about so many metres wide and repeats."""
        points = [np.asarray(p, float) for p in points]
        at, normal, uv, index = [], [], [], []
        along = 0.0
        # As often around it as fits, and then as long as it is wide.
        around = 2 * np.pi * max(radii)
        times = max(1, round(around / meters))
        tile = around / times
        side = None
        for i, (p, r) in enumerate(zip(points, radii)):
            ahead = unit(points[min(i + 1, len(points) - 1)] - points[max(i - 1, 0)])
            side = across(ahead)[0] if side is None else unit(side - ahead * np.dot(side, ahead))
            other = np.cross(ahead, side)
            along += np.linalg.norm(p - points[i - 1]) if i else 0.0
            for k in range(sides + 1):
                angle = 2 * np.pi * k / sides
                n = side * np.cos(angle) + other * np.sin(angle)
                at.append(p + n * r)
                normal.append(n)
                uv.append((k / sides * times, -along / tile))
            if i:
                a, b = (i - 1) * (sides + 1), i * (sides + 1)
                for k in range(sides):
                    index += [a + k, a + k + 1, b + k, a + k + 1, b + k + 1, b + k]
        self.add(look, at, normal, uv, np.ones(len(at)), index)

    def foot(self, look, points, radii, seed, meters=1.0, spread_out=1.0):
        """Where the trunk along these points goes into the ground: it gets wider and parts into roots."""
        points, radius = np.array(points), radii[0]
        stem = lambda y: [np.interp(y, points[:, 1], points[:, k]) for k in (0, 2)]
        rng = np.random.default_rng(seed)
        count, sides, rows = 5, 30, 8
        roots = [(i * 2 * np.pi / count + rng.normal(0, 0.25), rng.uniform(0.7, 1.3)) for i in range(count)]
        around = 2 * np.pi * radius
        times = max(1, round(around / meters))
        tall = 5 * radius
        at = np.zeros((rows + 1, sides + 1, 3))
        uv = np.zeros((rows + 1, sides + 1, 2))
        for i in range(rows + 1):
            low = 1 - i / rows
            high = -0.1 + (tall + 0.1) * (1 - low) ** 1.4
            near = np.clip(1 - (high - 0.05) / tall, 0, 1)
            x, z = stem(high)
            own = np.interp(high, points[:, 1], radii)
            for k in range(sides + 1):
                angle = 2 * np.pi * (k % sides) / sides
                away = [np.abs((angle - a + np.pi) % (2 * np.pi) - np.pi) for a, _ in roots]
                ridge = max(s * np.exp(-((d / 0.33) ** 2)) for d, (_, s) in zip(away, roots))
                r = own * 1.02 + radius * spread_out * (0.2 * near**2 + 1.1 * ridge * near**4)
                at[i, k] = [x + np.cos(angle) * r, high, z - np.sin(angle) * r]
                uv[i, k] = (k / sides * times, -high / (around / times))
        du = np.roll(at[:, :-1], -1, 1) - np.roll(at[:, :-1], 1, 1)
        du = np.concatenate([du, du[:, :1]], 1)
        dv = np.gradient(at, axis=0)
        normal = np.cross(du, dv)
        normal /= np.maximum(np.linalg.norm(normal, axis=-1, keepdims=True), 1e-9)
        # Dark where it meets the ground and between the roots.
        shade = 0.55 + 0.45 * np.sqrt(np.clip(at[..., 1], 0, None) / tall)
        index = []
        for i in range(rows):
            for k in range(sides):
                a, b = i * (sides + 1) + k, (i + 1) * (sides + 1) + k
                index += [a, a + 1, b, a + 1, b + 1, b]
        self.add(look, at.reshape(-1, 3), normal.reshape(-1, 3), uv.reshape(-1, 2), shade.ravel(), index)

    def card(self, look, foot, ahead, side, length, width, normals, shade, rows=1, droop=0.0, flip=False):
        """A picture that stands on its foot, both of its sides with the same light. `flip` lays it on its side."""
        at, uv, index = [], [], []
        for i in range(rows + 1):
            t = i / rows
            middle = foot + ahead * length * t - UP * droop * length * t * t
            for s in (-0.5, 0.5):
                at.append(middle + side * width * s)
                uv.append((t, 0.5 - s) if flip else (0.5 + s, 1 - t))
            if i:
                a = i * 2 - 2
                index += [a, a + 1, a + 2, a + 1, a + 3, a + 2]
                index += [a, a + 2, a + 1, a + 1, a + 2, a + 3]
        normal = [normals(p) for p in at]
        shades = [shade(p) for p in at]
        self.add(look, at, normal, uv, shades, index)

    def save(self, path):
        blob, views, accessors = bytearray(), [], []

        def view(data, target=None):
            while len(blob) % 4:
                blob.append(0)
            views.append(dict(buffer=0, byteOffset=len(blob), byteLength=len(data), **({"target": target} if target else {})))
            blob.extend(data)
            return len(views) - 1

        def accessor(values, kind, component, shape):
            entry = dict(bufferView=view(values.tobytes(), 34963 if shape == "INDEX" else 34962), componentType=component,
                         count=len(values), type="SCALAR" if shape == "INDEX" else shape)
            if kind == "at":
                entry.update(min=values.min(0).tolist(), max=values.max(0).tolist())
            accessors.append(entry)
            return len(accessors) - 1

        images, textures, materials, primitives = [], [], [], []

        def texture(picture):
            for i, (known, *_) in enumerate(images):
                if known is picture:
                    return i
            out = io.BytesIO()
            if picture.mode == "RGBA":
                picture.save(out, "PNG", optimize=True)
            else:
                picture.save(out, "JPEG", quality=88)
            images.append((picture, view(out.getvalue()), "image/png" if picture.mode == "RGBA" else "image/jpeg"))
            textures.append(dict(source=len(images) - 1, sampler=0))
            return len(images) - 1

        triangles = 0
        for look in self.looks:
            part = {k: np.concatenate(v) for k, v in self.parts[look["name"]].items()}
            color = texture(look["picture"])
            material = dict(name=look["name"], pbrMetallicRoughness=dict(
                baseColorTexture=dict(index=color), baseColorFactor=[*look["tint"], 1],
                metallicFactor=0, roughnessFactor=look["rough"]))
            if look["bumps"] is not None:
                material["normalTexture"] = dict(index=texture(look["bumps"]))
            if look["cut"]:
                material.update(alphaMode="MASK", alphaCutoff=0.4)
            if look["through"]:
                material["extensions"] = dict(KHR_materials_diffuse_transmission=dict(
                    diffuseTransmissionFactor=look["through"], diffuseTransmissionColorFactor=[1.0, 1.0, 0.55],
                    diffuseTransmissionColorTexture=dict(index=color)))
            materials.append(material)
            shade = np.repeat(part["shade"][:, None], 3, 1).astype(np.float32)
            primitives.append(dict(material=len(materials) - 1, attributes=dict(
                POSITION=accessor(part["at"], "at", 5126, "VEC3"), NORMAL=accessor(part["normal"], "", 5126, "VEC3"),
                TEXCOORD_0=accessor(part["uv"], "", 5126, "VEC2"), COLOR_0=accessor(shade, "", 5126, "VEC3")),
                indices=accessor(part["index"], "", 5125, "INDEX")))
            triangles += len(part["index"]) // 3
        file = dict(asset=dict(version="2.0", generator="make_plants.py"), scene=0, scenes=[dict(nodes=[0])],
                    nodes=[dict(name=path.stem, mesh=0)], meshes=[dict(primitives=primitives)], materials=materials,
                    textures=textures, samplers=[dict(magFilter=9729, minFilter=9987)],
                    images=[dict(bufferView=v, mimeType=kind) for _, v, kind in images],
                    bufferViews=views, accessors=accessors, buffers=[dict(byteLength=len(blob))])
        if any("extensions" in m for m in materials):
            file["extensionsUsed"] = ["KHR_materials_diffuse_transmission"]
        text = json.dumps(file, separators=(",", ":")).encode()
        text += b" " * (-len(text) % 4)
        blob.extend(b"\0" * (-len(blob) % 4))
        whole = 12 + 8 + len(text) + 8 + len(blob)
        path.write_bytes(struct.pack("<4sII", b"glTF", 2, whole) + struct.pack("<II", len(text), 0x4E4F534A) + text
                         + struct.pack("<II", len(blob), 0x004E4942) + blob)
        return triangles


def broadleaf(seed, tall, name, leaf, count, spread_out=1.0, cards=2, twig=0.6):
    """A tree that forks again and again, with leaves at the ends."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *scan(f"{name}_bark"))
    green = plant.look("leaves", *leaves(name, seed, count, leaf), cut=True, rough=0.65, through=0.5)
    middle = np.array([0, tall * 0.66, 0])
    size = np.array([tall * 0.4 * spread_out, tall * 0.36, tall * 0.4 * spread_out])
    ends = []

    def limb(at, ahead, length, radius, depth):
        points, radii = [at], [radius]
        steps = 5 if depth == 0 else 3
        for i in range(steps):
            # Twigs bend to the light.
            ahead = unit(ahead + rng.normal(0, 0.10 + 0.03 * depth, 3) + UP * 0.07 * depth)
            at = at + ahead * length / steps
            points.append(at)
            radii.append(radius * (1 - (0.45 if depth < 4 else 0.8) * (i + 1) / steps))
        line = list(points)
        if depth == 0:
            plant.foot(wood, points, radii, seed)
            points[0] = line[0] = points[0] - UP * 0.3
        elif depth < 3:
            # It grows out of the middle of another, and its end must not look out on the other side.
            first = unit(points[1] - points[0])
            points.insert(1, points[0] + first * radius * 1.3)
            radii = [radius * 0.4, *radii]
        plant.tube(wood, points, radii, [10, 7, 5, 4, 3][min(depth, 4)])
        if depth >= 3:
            ends.extend((p, ahead) for p in points[1:])
        if depth == 4:
            return
        count = [6, 4, 3, 3][depth]
        around = rng.uniform(0, 7)
        for i in range(count):
            t = 1.0 if i == 0 else rng.uniform(0.35, 0.95)
            place = min(int(t * steps), steps - 1)
            f = t * steps - place
            start = line[place] * (1 - f) + line[place + 1] * f
            side = across(ahead)[0]
            angle = 0.25 if i == 0 else rng.uniform(0.7, 1.1) * spread_out
            way = turned(turned(ahead, side, angle), ahead, around + i * 2.4)
            limb(start, way, length * rng.uniform(0.55, 0.72), radius * (0.55 if i == 0 else 0.42), depth + 1)

    limb(np.zeros(3), UP, tall * 0.42, tall * 0.026, 0)
    # As if the crown were one round thing. That is how light falls on a tree from some way off.
    outward = lambda p: unit((np.asarray(p) - middle) / size + UP * 0.25)
    shade = lambda p: np.clip(0.8 + 0.25 * np.linalg.norm((np.asarray(p) - middle) / size), 0.8, 1.0)
    for at, ahead in ends:
        for i in range(cards):
            way = unit(ahead + rng.normal(0, 0.7, 3))
            # The first shows its face to who looks at the tree, the second fills the outline where that is thin.
            side = faced(way, outward(at) * (1 - i % 2) + rng.normal(0, 0.45, 3))
            length = rng.uniform(0.085, 0.115) * tall * twig
            plant.card(green, at - way * length * 0.2, way, side, length, length, outward, shade)
    return plant


def pine(seed, tall):
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *scan("pine_bark"))
    green = plant.look("needles", *needles(seed), cut=True, rough=0.8, through=0.15)
    lean = rng.normal(0, 0.015, 3) * [1, 0, 1]
    stem = lambda t: np.array([0, tall * t, 0]) + lean * tall * t * t
    plant.tube(wood, [stem(t) - UP * 0.3 * (t == 0) for t in np.linspace(0, 1, 9)],
               [tall * 0.016 * (1 - t) ** 0.8 + 0.01 for t in np.linspace(0, 1, 9)], 9)
    heights = np.linspace(0, 0.25, 6)
    plant.foot(wood, [stem(t) for t in heights], [tall * 0.016 * (1 - t) ** 0.8 + 0.01 for t in heights], seed,
               spread_out=0.75)
    t = 0.14
    while t < 0.975:
        reach = tall * 0.2 * (1 - t) ** 0.75 + 0.25
        count = 8 if t < 0.8 else 6
        around = rng.uniform(0, 7)
        normals = lambda p: unit((np.asarray(p) - stem(t)) * [1, 0.4, 1] + UP * 0.55 * reach)
        shade = lambda p: np.clip(0.65 + 0.4 * np.linalg.norm((np.asarray(p) - stem(t)) * [1, 0, 1]) / reach, 0.6, 1)
        for i in range(count):
            angle = around + i * 2 * np.pi / count + rng.normal(0, 0.12)
            rise = -0.05 + 0.75 * t + rng.normal(0, 0.06)
            ahead = unit([np.cos(angle), rise, np.sin(angle)])
            level = unit(np.cross(ahead, UP))
            own = reach * rng.uniform(0.8, 1.08)
            foot = stem(t + rng.normal(0, 0.01))
            # The limb hangs under what it carries, and its end looks up again.
            on = lambda f: foot + ahead * own * f - UP * own * 0.22 * np.sin(np.pi * f * 0.8)
            thick = 0.008 + 0.009 * own
            plant.tube(wood, [on(f) for f in (0, 0.35, 0.7, 0.95)], [thick, thick * 0.7, thick * 0.4, 0.004], 4)
            pairs = max(2, round(own / 0.42))
            sprays = [(0.8, 0)] + [((k + 0.6) / pairs * 0.85, side) for k in range(pairs) for side in (-1, 1)]
            for f, side in sprays:
                # The nearer to the stem, the fewer needles are left.
                size = min(1.05, own * 0.75) * rng.uniform(0.8, 1.1) * (0.75 + 0.25 * min(f * 2, 1))
                way = ahead if side == 0 else turned(ahead, UP, side * rng.uniform(0.75, 1.05))
                way = unit(way - UP * rng.uniform(0.0, 0.35))
                # Tilted, or who stands beside the tree would see nothing but their edges.
                flat = turned(unit(np.cross(way, UP)), way, rng.choice([-1, 1]) * rng.uniform(0.35, 1.0))
                plant.card(green, on(f), way, flat, size, size * 0.55, normals, shade, 1, 0, True)
        t += 0.03 + 0.014 * (1 - t)
    return plant


def bush(seed, tall):
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *scan("pine_bark"))
    green = plant.look("leaves", *leaves("hazel", seed, 60, 0.15), cut=True, rough=0.6, through=0.5)
    middle = np.array([0, tall * 0.35, 0])
    outward = lambda p: unit(np.asarray(p) - middle + UP * tall * 0.2)
    shade = lambda p: np.clip(0.6 + 0.5 * np.linalg.norm(np.asarray(p) - middle) / tall / 0.7, 0.6, 1)
    for i in range(9):
        angle, out = i * 2.4, rng.uniform(0.25, 0.9)
        ahead = unit([np.cos(angle) * out, 1, np.sin(angle) * out])
        tip = ahead * tall * rng.uniform(0.6, 0.85)
        plant.tube(wood, [-UP * 0.1, tip * 0.5 + rng.normal(0, 0.03, 3), tip], [0.022, 0.014, 0.005], 4)
        for t in (0.35, 0.55, 0.75, 0.95):
            for i in range(3):
                way = unit(ahead + rng.normal(0, 0.7, 3))
                side = faced(way, outward(tip * t) * (i > 0) + rng.normal(0, 0.45, 3))
                size = tall * rng.uniform(0.34, 0.46)
                plant.card(green, tip * t - way * size * 0.2, way, side, size, size, outward, shade)
    return plant


def flower(seed):
    rng = np.random.default_rng(seed)
    plant = Plant()
    stalk = plant.look("stalk", painted(np.full((4, 4), 0.5), (60, 100, 40), (90, 130, 50)), rough=0.8)
    petals = plant.look("petals", blossom(), cut=True, rough=0.7, through=0.35)
    for i in range(5):
        angle = i * 2.4
        out = 0.03 + 0.035 * i
        foot = np.array([np.cos(angle) * out, -0.02, np.sin(angle) * out])
        tip = foot + [np.cos(angle) * 0.04, rng.uniform(0.2, 0.36), np.sin(angle) * 0.04]
        plant.tube(stalk, [foot, tip], [0.004, 0.003], 3)
        way = unit([np.cos(angle) * 0.4, 1, np.sin(angle) * 0.4])
        side, other = across(way)
        size = rng.uniform(0.055, 0.075)
        plant.card(petals, tip - other * size / 2, other, side, size, size, lambda p: way, lambda p: 1.0)
    return plant


def twig(plant, look, rng, at, ahead, length, radius):
    """A dry branch on the ground that forks once or twice."""
    points = [at]
    for _ in range(4):
        ahead = unit(ahead + rng.normal(0, 0.3, 3) * [1, 0.2, 1])
        points.append(points[-1] + ahead * length / 4)
    points = [p + UP * max(radius * 0.8 - p[1], 0) for p in points]
    plant.tube(look, points, [radius * (1 - 0.21 * i) for i in range(5)], 6 if radius > 0.02 else 4, 0.5)
    if length > 0.25:
        for k in (1, 2, 3):
            side = turned(ahead, UP, rng.choice([-1, 1]) * rng.uniform(0.5, 1.0)) + UP * rng.uniform(-0.05, 0.3)
            twig(plant, look, rng, points[k], unit(side), length * rng.uniform(0.25, 0.45), radius * 0.45)


def litter(seed):
    """What lies on the ground of a wood: loose leaves, each bent its own way, and dry twigs."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("twigs", *scan("pine_bark"), tint=(0.8, 0.72, 0.62))
    dead = plant.look("dead leaves", *dead_leaves(["oak", "hazel", "birch", "oak"]), cut=True, rough=0.75)
    for i in range(5):
        angle, out = rng.uniform(0, 7), rng.uniform(0, 0.45)
        ahead = unit([np.cos(angle * 3), 0, np.sin(angle * 3)])
        foot = np.array([np.cos(angle) * out, 0, np.sin(angle) * out])
        twig(plant, wood, rng, foot, ahead, rng.uniform(0.1, 0.24), rng.uniform(0.003, 0.006))
    for i in range(34):
        angle, out = rng.uniform(0, 7), 0.6 * np.sqrt(rng.uniform(0, 1))
        size = rng.uniform(0.05, 0.085)
        ahead = unit([np.cos(i * 2.4), rng.uniform(-0.15, 0.25), np.sin(i * 2.4)])
        side = turned(unit(np.cross(ahead, UP)), ahead, rng.normal(0, 0.35))
        foot = np.array([np.cos(angle) * out, 0, np.sin(angle) * out])
        curl = rng.uniform(0.1, 0.4) * size
        corner = np.array([i % 2, i // 2 % 2]) / 2
        at, uv = [], []
        for r in range(3):
            for c in range(3):
                x, y = c / 2, r / 2
                lift = UP * curl * ((x - 0.5) ** 2 * 4 * 0.7 + (y - 0.5) ** 2 * 4 * 0.5)
                at.append(foot + side * (x - 0.5) * size + ahead * (y - 0.5) * size + lift)
                uv.append(corner + np.array([x, 1 - y]) / 2)
        # It touches the ground.
        at = np.array(at) - UP * (min(p[1] for p in at) - 0.002)
        index = []
        for r in range(2):
            for c in range(2):
                a = r * 3 + c
                index += [a, a + 1, a + 3, a + 1, a + 4, a + 3, a, a + 3, a + 1, a + 1, a + 3, a + 4]
        face = unit(np.cross(side, ahead))
        face = face if face[1] > 0 else -face
        shade = np.full(9, rng.uniform(0.7, 1.1))
        plant.add(dead, at, [unit(face * 0.6 + UP * 0.4)] * 9, uv, shade, index)
    return plant


def round_shell(rows, sides, radius_at, height_at):
    """Points of a shape around the axis up, with their normals and triangles. Both functions take how far down it is
    from the top, 0 to 1, and an angle."""
    at = np.array([[[np.cos(a) * radius_at(t, a), height_at(t, a), np.sin(a) * radius_at(t, a)]
                    for a in np.linspace(0, 2 * np.pi, sides + 1)] for t in np.linspace(0, 1, rows + 1)])
    at[:, -1] = at[:, 0]
    ring = at[:, :-1]
    along = np.gradient(ring, axis=0)
    around = np.roll(ring, -1, 1) - np.roll(ring, 1, 1)
    normal = np.cross(around, along)
    normal[0] = UP
    normal /= np.maximum(np.linalg.norm(normal, axis=-1, keepdims=True), 1e-12)
    normal = np.concatenate([normal, normal[:, :1]], 1)
    index = []
    for i in range(rows):
        for k in range(sides):
            a, b = i * (sides + 1) + k, (i + 1) * (sides + 1) + k
            index += ([a, a + 1, b] if i else []) + [a + 1, b + 1, b]
    return at.reshape(-1, 3), normal.reshape(-1, 3), index


def cones(seed):
    """Two open cones of a pine that lie on their sides, scale by scale."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    grain = np.clip(0.5 + 0.35 * smooth_noise(rng, (128, 128), (9, 26)) + 0.2 * smooth_noise(rng, (128, 128), (30, 60)), 0, 1)
    look = plant.look("cone", painted(grain, (92, 62, 40), (176, 132, 92)), relief(grain, 1.4), rough=0.85)
    for foot, way, length in ((np.array([-0.035, 0, 0.01]), 0.5, 0.062), (np.array([0.05, 0, -0.045]), 2.6, 0.05)):
        ahead = unit([np.cos(way), 0.12, np.sin(way)])
        side, other = across(ahead)
        wide = length * 0.34
        middle = foot + UP * wide * 0.95
        plant.tube(look, [middle + ahead * length * t for t in (-0.45, 0, 0.45)], [wide * 0.4, wide * 0.45, wide * 0.12], 5, 0.1)
        count = 46
        for i in range(count):
            t = (i + 0.5) / count
            angle = i * 2.39996
            out = side * np.cos(angle) + other * np.sin(angle)
            round_ = np.cross(ahead, out)
            size = wide * (0.35 + 0.95 * np.sin(np.pi * (0.12 + 0.8 * t)) ** 0.7)
            root = middle + ahead * length * (t - 0.5) + out * wide * 0.2
            tip = root + unit(out + ahead * (0.25 + 0.9 * t)) * size * rng.uniform(0.9, 1.05)
            broad = size * 0.42
            thick = ahead * size * 0.13
            # A leaf of wood with a thick end, open below.
            points = [root - round_ * broad * 0.4, root + round_ * broad * 0.4, tip - round_ * broad, tip + round_ * broad,
                      tip + unit(tip - root) * broad * 0.4 + thick * 0.3, tip - round_ * broad - thick, tip + round_ * broad - thick]
            face = unit(np.cross(round_, tip - root))
            face = face if np.dot(face, ahead) > 0 else -face
            end = unit(tip - root)
            index = [0, 1, 2, 1, 3, 2, 2, 3, 4, 2, 4, 5, 4, 3, 6, 4, 6, 5, 0, 5, 1, 1, 5, 6]
            corners = np.array(points)
            # All of them to the outside, whichever way round they were written.
            inside = corners.mean(0)
            triangles = np.array(index).reshape(-1, 3)
            turns = np.cross(corners[triangles[:, 1]] - corners[triangles[:, 0]], corners[triangles[:, 2]] - corners[triangles[:, 0]])
            wrong = np.einsum("ij,ij->i", turns, corners[triangles].mean(1) - inside) < 0
            triangles[wrong] = triangles[wrong][:, ::-1]
            normal = [face, face, unit(face + end), unit(face + end), end, unit(end - face), unit(end - face)]
            u, v = rng.uniform(0, 1, 2)
            uv = [(u, v), (u + 0.1, v), (u - 0.05, v + 0.3), (u + 0.15, v + 0.3), (u + 0.05, v + 0.36), (u, v + 0.4), (u + 0.1, v + 0.4)]
            plant.add(look, points, normal, uv, [0.3, 0.3, 0.95, 0.95, 1.15, 0.6, 0.6], triangles.ravel())
    return plant


def sticks(seed):
    """Broken ends of dry branches, no longer than a hand or two."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("sticks", *(im.resize((512, 512), Image.LANCZOS) for im in scan("pine_bark")), tint=(0.85, 0.76, 0.66))
    for i in range(13):
        angle, out = i * 2.4, 0.62 * np.sqrt((i + 0.5) / 13)
        way = rng.uniform(0, 2 * np.pi)
        foot = np.array([np.cos(angle) * out, 0, np.sin(angle) * out])
        twig(plant, wood, rng, foot, np.array([np.cos(way), 0, np.sin(way)]), rng.uniform(0.09, 0.34), rng.uniform(0.0025, 0.007))
    return plant


def pebbles(seed):
    """Small stones that lie loose, half in the ground."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    grain = np.clip(0.5 + 0.25 * smooth_noise(rng, (256, 256), (7, 7)) + 0.2 * smooth_noise(rng, (256, 256), (40, 40))
                    + 0.18 * rng.normal(0, 1, (256, 256)), 0, 1)
    look = plant.look("pebbles", painted(grain, (138, 130, 118), (206, 198, 184)), relief(grain, 0.8), rough=0.85)
    for i in range(12):
        angle, out = i * 2.4 + rng.normal(0, 0.4), 0.5 * np.sqrt((i + 0.5) / 12)
        size = 0.01 + 0.028 * rng.uniform(0, 1) ** 2.2
        flat, long, turn = rng.uniform(0.5, 0.8), rng.uniform(1, 1.5), rng.uniform(0, 7)
        # Broken stone: a few flat sides cut off a ball.
        ways = rng.normal(0, 1, (9, 3))
        ways /= np.linalg.norm(ways, axis=1, keepdims=True)
        ways[:, 1] = np.abs(ways[:, 1])
        cuts = rng.uniform(0.62, 0.95, 9)

        def reach(t, a):
            down = np.pi * 0.68 * t
            way = np.array([np.sin(down) * np.cos(a), np.cos(down), np.sin(down) * np.sin(a)])
            return size * min(1.0, *(c / max(way @ w, 1e-3) for w, c in zip(ways, cuts))), way
        at, normal, index = round_shell(4, 7, lambda t, a: reach(t, a)[0] * np.sin(np.pi * 0.68 * t), lambda t, a: reach(t, a)[0] * reach(t, a)[1][1] * flat)
        s, c = np.sin(turn), np.cos(turn)
        round_ = np.array([[c, 0, s], [0, 1, 0], [-s, 0, c]])
        at = at * [long, 1, 1] @ round_.T + [np.cos(angle) * out, size * 0.1, np.sin(angle) * out]
        normal = normal / [long, 1, 1]
        normal = normal / np.linalg.norm(normal, axis=1, keepdims=True) @ round_.T
        shade = rng.uniform(0.6, 1.1) * np.clip(0.75 + 12 * at[:, 1], 0.6, 1)
        plant.add(look, at, normal, at[:, [0, 2]] * 8 + rng.uniform(0, 1, 2) + at[:, 1:2] * 5, shade, index)
    return plant


def cushion(seed):
    """Moss that has grown into low domes over what lay there."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    ready = HERE.parents[4] / "platform/materials/ready/pictures"
    pictures = [Image.open(ready / f"moss_{k}.jpg").convert("RGB").resize((512, 512), Image.LANCZOS) for k in ("color", "relief")]
    look = plant.look("moss", *pictures, rough=0.95, tint=(1, 1.02, 0.8))
    for x, z, size, high in ((0, 0, 0.27, 0.05), (0.27, 0.13, 0.2, 0.034), (-0.17, 0.25, 0.17, 0.03), (0.08, -0.3, 0.14, 0.024), (-0.3, -0.1, 0.12, 0.02)):
        waves = rng.uniform(0, 7, 4)
        edge = lambda a: 1 + 0.2 * np.sin(2 * a + waves[0]) + 0.14 * np.sin(3 * a + waves[1]) + 0.08 * np.sin(5 * a + waves[2])
        lift = lambda t, a: high * ((1 - t * t) ** 0.8 * (1 + 0.12 * np.sin(3 * a + waves[3]) * t) - 0.12)
        at, normal, index = round_shell(5, 14, lambda t, a: size * t * edge(a), lift)
        at = at + [x, 0, z]
        shade = np.clip(0.75 + 0.4 * at[:, 1] / high, 0.6, 1.1)
        plant.add(look, at, normal, at[:, [0, 2]] * 1.8, shade, index)
    return plant


def main():
    folder = HERE / "models"
    folder.mkdir(exist_ok=True)
    grown = dict(
        oak=broadleaf(3, 9.0, "oak", 0.17, 42, 1.15),
        birch=broadleaf(8, 11.0, "birch", 0.13, 60, 0.62),
        pine=pine(4, 15.0),
        bush=bush(6, 1.3),
        flower=flower(9),
        litter=litter(5),
        cones=cones(2),
        sticks=sticks(7),
        pebbles=pebbles(4),
        cushion=cushion(3),
    )
    for name, plant in grown.items():
        path = folder / f"{name}.glb"
        triangles = plant.save(path)
        print(f"{name}: {triangles} triangles, {path.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
