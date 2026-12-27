#!/usr/bin/env python3
"""Grows the trees, bushes, ferns and stones of this example, with their pictures, from numbers alone. Every plant has
its foot at the origin and +Y up. Needs numpy and Pillow.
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


def bark(seed, dark, light):
    rng = np.random.default_rng(seed)
    size = (512, 256)
    bend = smooth_noise(rng, size, (6, 4)) * 0.6 + smooth_noise(rng, size, (17, 9)) * 0.25
    x = np.arange(size[1])[None, :] / size[1]
    ridges = 0.5 + 0.5 * np.cos((x * 9 + bend) * 2 * np.pi)
    height = ridges**0.6 * 0.75 + 0.15 * smooth_noise(rng, size, (40, 60)) + 0.12 * smooth_noise(rng, size, (90, 24))
    return painted(height, dark, light), relief(height, 3.0)


def stone():
    rng = np.random.default_rng(5)
    size = (256, 256)
    height = sum(smooth_noise(rng, size, (c, c)) * 0.5**i for i, c in enumerate((5, 11, 23, 47, 95))) * 0.35 + 0.5
    return painted(height, (74, 72, 66), (158, 153, 140)), relief(height, 2.5)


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


def leaves(seed, light, count=70, size=512):
    """A twig that comes in from the bottom middle, with leaves all over the rest."""
    rng = np.random.default_rng(seed)
    big = size * 2
    image = Image.new("RGBA", (big, big))
    draw = ImageDraw.Draw(image)
    tips = []
    for i in range(6):
        angle = -np.pi / 2 + (i - 2.5) * 0.45 + rng.normal(0, 0.08)
        tips.append((big / 2 + np.cos(angle) * big * 0.36, big * 0.6 + np.sin(angle) * big * 0.42))
    for tip in tips:
        draw.line([(big / 2, big * 0.98), (big / 2, big * 0.72), tip], fill=(74, 60, 38, 255), width=big // 130)
    for i in range(count * 3):
        tip = tips[i % len(tips)]
        t = rng.uniform(0.15, 1.0)
        at = (big / 2 + (tip[0] - big / 2) * t, big * 0.72 + (tip[1] - big * 0.72) * t)
        turn = np.arctan2(tip[1] - big * 0.72, tip[0] - big / 2) + rng.choice([-1, 1]) * rng.uniform(0.3, 1.3)
        length = big * rng.uniform(0.075, 0.115)
        shade = rng.uniform(0.6, 1.0) * (0.7 + 0.3 * i / (count * 3))
        # Young ones are more yellow, old ones more blue.
        age = rng.normal(0, 0.09)
        color = tuple(int(np.clip(c * shade * f, 0, 255)) for c, f in zip(light, (1 + age, 1, 1 - 1.5 * age)))
        shape = leaf_shape(at, turn, length, length * rng.uniform(0.42, 0.55))
        draw.polygon(shape, fill=(*color, 255))
        vein = tuple(int(min(c * 1.25, 255)) for c in color)
        end = (at[0] + np.cos(turn) * length * 0.9, at[1] + np.sin(turn) * length * 0.9)
        draw.line([at, end], fill=(*vein, 255), width=2)
    return spread(image.resize((size, size), Image.LANCZOS))


def needles(seed, size=512):
    """A branch of a pine from the left to the right edge."""
    rng = np.random.default_rng(seed)
    big = size * 2
    image = Image.new("RGBA", (big, big // 2))
    draw = ImageDraw.Draw(image)
    middle = big / 4

    def twig(x, y, angle, length, wide):
        draw.line([(x, y), (x + np.cos(angle) * length, y + np.sin(angle) * length)], fill=(82, 62, 40, 255), width=wide)
        for i in range(int(length / 5)):
            t = i * 5 / length
            px, py = x + np.cos(angle) * length * t, y + np.sin(angle) * length * t
            for side in (-1, 1):
                turn = angle + side * rng.uniform(0.5, 1.0)
                far = big * rng.uniform(0.028, 0.045)
                shade = rng.uniform(0.6, 1.0)
                color = tuple(int(c * shade) for c in (74, 112, 58))
                draw.line([(px, py), (px + np.cos(turn) * far, py + np.sin(turn) * far)], fill=(*color, 255), width=5)

    for i in range(13):
        t = (i + 0.5) / 13
        for side in (-1, 1):
            length = big * 0.24 * (1 - t) ** 0.7 + big * 0.02
            twig(big * (0.04 + 0.86 * t), middle, side * rng.uniform(0.7, 0.95), min(length, middle * 1.05), 5)
    twig(0, middle, 0, big * 0.93, 11)
    return spread(image.resize((size, size // 2), Image.LANCZOS))


def frond(seed, size=256):
    """A leaf of a fern from the bottom to the top."""
    rng = np.random.default_rng(seed)
    big = size * 4
    image = Image.new("RGBA", (big // 2, big))
    draw = ImageDraw.Draw(image)
    middle = big / 4
    for i in range(26):
        t = (i + 0.5) / 26
        reach = big * 0.23 * np.sin(np.pi * min(t * 0.8 + 0.2, 1.0)) ** 0.8
        for side in (-1, 1):
            shade = rng.uniform(0.7, 1.0)
            color = tuple(int(c * shade) for c in (84, 128, 48))
            angle = -np.pi / 2 + side * (1.25 - 0.35 * t)
            draw.polygon(leaf_shape((middle, big * (0.98 - 0.94 * t)), angle, reach, big * 0.034), fill=(*color, 255))
    draw.line([(middle, big), (middle, big * 0.05)], fill=(96, 110, 50, 255), width=big // 120)
    return spread(image.resize((size // 2, size), Image.LANCZOS))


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
        """A limb through these points. The picture goes around once and repeats along it."""
        points = [np.asarray(p, float) for p in points]
        at, normal, uv, index = [], [], [], []
        along = 0.0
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
                uv.append((k / sides * max(1, round(radii[0] * 2 * np.pi / 0.7)), -along / meters / 1.4))
            if i:
                a, b = (i - 1) * (sides + 1), i * (sides + 1)
                for k in range(sides):
                    index += [a + k, a + k + 1, b + k, a + k + 1, b + k + 1, b + k]
        self.add(look, at, normal, uv, np.ones(len(at)), index)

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
            for i, (known, _) in enumerate(images):
                if known is picture:
                    return i
            out = io.BytesIO()
            picture.save(out, "PNG", optimize=True)
            images.append((picture, view(out.getvalue())))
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
                    images=[dict(bufferView=v, mimeType="image/png") for _, v in images],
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


def broadleaf(seed, tall, color, bark_colors, spread_out=1.0, cards=2):
    """A tree that forks again and again, with leaves at the ends."""
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *bark(seed, *bark_colors))
    green = plant.look("leaves", leaves(seed, color), cut=True, rough=0.9, through=0.4)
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
            radii[0] *= 1.5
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
    shade = lambda p: np.clip(0.6 + 0.45 * np.linalg.norm((np.asarray(p) - middle) / size), 0.6, 1.0)
    for at, ahead in ends:
        for _ in range(cards):
            way = unit(ahead + rng.normal(0, 0.7, 3))
            side = turned(across(way)[0], way, rng.uniform(0, 7))
            length = rng.uniform(0.085, 0.115) * tall
            plant.card(green, at - way * length * 0.2, way, side, length, length, outward, shade)
    return plant


def pine(seed, tall):
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *bark(seed, (52, 38, 30), (126, 94, 72)))
    green = plant.look("needles", needles(seed), cut=True, rough=0.8, through=0.25)
    lean = rng.normal(0, 0.015, 3) * [1, 0, 1]
    stem = lambda t: np.array([0, tall * t, 0]) + lean * tall * t * t
    plant.tube(wood, [stem(t) - UP * 0.3 * (t == 0) for t in np.linspace(0, 1, 9)],
               [tall * 0.016 * (1 - t) ** 0.8 * (1.4 if t == 0 else 1) + 0.01 for t in np.linspace(0, 1, 9)], 9)
    t = 0.16
    while t < 0.985:
        reach = tall * 0.21 * (1 - t) ** 0.75 + 0.25
        count = 7 if t < 0.8 else 5
        around = rng.uniform(0, 7)
        for i in range(count):
            angle = around + i * 2 * np.pi / count + rng.normal(0, 0.12)
            rise = -0.1 + 0.75 * t + rng.normal(0, 0.06)
            ahead = unit([np.cos(angle), rise, np.sin(angle)])
            level = unit(np.cross(ahead, UP))
            own = reach * rng.uniform(0.8, 1.08)
            foot = stem(t + rng.normal(0, 0.006))
            normals = lambda p: unit((np.asarray(p) - stem(t)) * [1, 0.4, 1] + UP * 0.55 * reach)
            shade = lambda p: np.clip(0.45 + 0.6 * np.linalg.norm((np.asarray(p) - stem(t)) * [1, 0, 1]) / reach, 0.4, 1)
            for roll in (0.3, -0.75):
                plant.card(green, foot, ahead, turned(level, ahead, roll), own, own * 0.52, normals, shade, 2, 0.16, True)
        t += 0.034 + 0.018 * (1 - t)
    return plant


def bush(seed, tall):
    rng = np.random.default_rng(seed)
    plant = Plant()
    wood = plant.look("bark", *bark(seed, (58, 46, 34), (120, 98, 74)))
    green = plant.look("leaves", leaves(seed, (104, 140, 58)), cut=True, rough=0.7, through=0.4)
    middle = np.array([0, tall * 0.35, 0])
    outward = lambda p: unit(np.asarray(p) - middle + UP * tall * 0.2)
    shade = lambda p: np.clip(0.35 + 0.75 * np.linalg.norm(np.asarray(p) - middle) / tall / 0.7, 0.35, 1)
    for i in range(9):
        angle, out = i * 2.4, rng.uniform(0.25, 0.9)
        ahead = unit([np.cos(angle) * out, 1, np.sin(angle) * out])
        tip = ahead * tall * rng.uniform(0.6, 0.85)
        plant.tube(wood, [-UP * 0.1, tip * 0.5 + rng.normal(0, 0.03, 3), tip], [0.022, 0.014, 0.005], 4)
        for t in (0.35, 0.55, 0.75, 0.95):
            for _ in range(3):
                way = unit(ahead + rng.normal(0, 0.7, 3))
                side = turned(across(way)[0], way, rng.uniform(0, 7))
                size = tall * rng.uniform(0.34, 0.46)
                plant.card(green, tip * t - way * size * 0.2, way, side, size, size, outward, shade)
    return plant


def fern(seed):
    rng = np.random.default_rng(seed)
    plant = Plant()
    green = plant.look("frond", frond(seed), cut=True, rough=0.7, through=0.45)
    for i in range(11):
        angle = i * 2 * np.pi / 11 + rng.normal(0, 0.15)
        rise = rng.uniform(0.9, 1.7)
        ahead = unit([np.cos(angle), rise, np.sin(angle)])
        side = unit(np.cross(ahead, UP))
        length = rng.uniform(0.6, 0.85)
        normals = lambda p: unit(np.asarray(p) * [1, 0, 1] + UP * 0.7)
        shade = lambda p: np.clip(0.45 + np.linalg.norm(p) * 0.75, 0.4, 1)
        plant.card(green, np.zeros(3), ahead, side, length, length * 0.42, normals, shade, 4, rng.uniform(0.5, 0.75))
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


def boulder(seed, detail=16):
    rng = np.random.default_rng(seed)
    plant = Plant()
    look = plant.look("stone", *stone(), rough=0.92)
    cuts = [(unit(rng.normal(0, 1, 3)), rng.uniform(0.62, 0.95)) for _ in range(14)]
    for axis in range(3):
        for sign in (-1, 1):
            u, v = (axis + 1) % 3, (axis + 2) % 3
            at, uv = [], []
            for a in np.linspace(-1, 1, detail + 1):
                for b in np.linspace(-1, 1, detail + 1):
                    p = np.zeros(3)
                    p[axis], p[u], p[v] = sign, np.tan(a * np.pi / 4), np.tan(b * np.pi / 4)
                    way = unit(p)
                    # A ball that has been cut flat many times.
                    far = min([1.0] + [reach / max(np.dot(way, n), 1e-6) for n, reach in cuts if np.dot(way, n) > 0])
                    far *= 1 + 0.02 * np.sin(way @ [9, 7, 11] + seed) + 0.012 * np.sin(way @ [-23, 31, 17])
                    at.append(way * far * [1, 0.7, 0.85] + UP * 0.35)
                    uv.append((a, b))
            at = np.array(at)
            index = []
            for i in range(detail):
                for k in range(detail):
                    q = i * (detail + 1) + k
                    index += [q, q + detail + 1, q + 1, q + 1, q + detail + 1, q + detail + 2]
            index = np.array(index).reshape(-1, 3)
            index = index if sign > 0 else index[:, ::-1]
            normal = np.zeros_like(at)
            faces = np.cross(at[index[:, 1]] - at[index[:, 0]], at[index[:, 2]] - at[index[:, 0]])
            for k in range(3):
                np.add.at(normal, index[:, k], faces)
            normal /= np.linalg.norm(normal, axis=1, keepdims=True)
            shade = np.clip(0.6 + at[:, 1] * 0.5, 0.55, 1)
            plant.add(look, at, normal, uv, shade, index.ravel())
    return plant


def main():
    folder = HERE / "models"
    folder.mkdir(exist_ok=True)
    grown = dict(
        oak=broadleaf(3, 9.0, (112, 148, 56), ((62, 50, 38), (136, 116, 90)), 1.15),
        birch=broadleaf(8, 11.0, (142, 164, 66), ((110, 106, 98), (222, 218, 208)), 0.62),
        pine=pine(4, 15.0),
        bush=bush(6, 1.3),
        fern=fern(2),
        flower=flower(9),
        boulder=boulder(12),
    )
    for name, plant in grown.items():
        path = folder / f"{name}.glb"
        triangles = plant.save(path)
        print(f"{name}: {triangles} triangles, {path.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
