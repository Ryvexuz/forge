#!/usr/bin/env python3
"""Writes the models of this game to models/. They are made of numbers in this file only.

shapes.py has the shapes, make_textures.py the pictures. Run make_levels.py afterwards, which puts
the new sizes and hashes into the levels. Everything stands on y = 0 and faces -Z.
"""

import math
import sys
from pathlib import Path

import numpy as np

from shapes import Look, Model, turn, unit, vec

HERE = Path(__file__).parent

IRON = Look("iron", (1, 1, 1), 1, 1, "iron", 1.3)
DARK = Look("dark iron", (0.42, 0.43, 0.48), 1, 1, "iron", 1.3)
BLACK = Look("soot", (0.035, 0.034, 0.038), 0.75, 0.2)
STEEL = Look("steel", (0.62, 0.63, 0.66), 1, 1, "metal", 0.6)
# Scripts let it glow by this name.
BARREL = Look("barrel", (0.62, 0.63, 0.66), 1, 1, "metal", 0.6)
BRASS = Look("brass", (0.95, 0.60, 0.22), 1, 1, "metal", 0.6)
COPPER = Look("copper", (0.88, 0.40, 0.22), 1, 1, "metal", 0.6)
SETTS = Look("setts", (1, 1, 1), 1, 0, "setts", 3.4)
SLAG = Look("slag", (1, 1, 1), 1, 0, "slag", 5)
PLATE = Look("plate", (1, 1, 1), 1, 1, "plate", 2)
SHEET = Look("sheet", (1, 1, 1), 1, 1, "sheet", 1.7)
BRICK = Look("brick", (1, 1, 1), 1, 0, "brick", 2)
SOOTED = Look("sooted brick", (0.52, 0.47, 0.46), 1, 0, "brick", 2)
CAST = Look("concrete", (1, 1, 1), 1, 0, "cast", 2.5)
WOOD = Look("wood", (1, 1, 1), 1, 0, "wood", 1)
HAZARD = Look("hazard", (1, 1, 1), 1, 1, "hazard", 0.9)
RED = Look("red paint", (0.52, 0.045, 0.03), 1, 1, "paint", 1.2)
RUST = Look("rust paint", (0.40, 0.13, 0.055), 1, 1, "paint", 1.2)
GREEN = Look("green paint", (0.06, 0.17, 0.13), 1, 1, "paint", 1.4)
TEAL = Look("teal paint", (0.045, 0.30, 0.33), 1, 1, "paint", 1.2)
COAL = Look("coal", (0.028, 0.028, 0.033), 0.42)
RUBBER = Look("rubber", (0.03, 0.03, 0.032), 0.85)
LEATHER = Look("leather", (0.24, 0.115, 0.055), 0.8, 0, "cloth", 0.5)
MELT = Look("melt", (1, 1, 1), 1, 0, "melt", 0.9, (1, 1, 1), 1.1, "melt_glow.jpg")
FIRE = Look("fire", (0.05, 0.02, 0.01), 0.6, 0, glow=(1.0, 0.46, 0.10), strength=12)
EMBER = Look("ember", (0.05, 0.02, 0.01), 0.6, 0, glow=(1.0, 0.33, 0.045), strength=8)
# Materials of nodes make these two as hot as the fire is, see make_levels.py.
# A script makes these glow by their name.
SLOT = Look("slot", (0.05, 0.02, 0.01), 0.6)
COALS = Look("coals", (0.05, 0.045, 0.045), 0.9)
LINING = Look("lining", (0.46, 0.34, 0.29), 1, 0, "brick", 1.6)
LAMP = Look("lamp", (0.9, 0.8, 0.6), 0.4, 0, glow=(1.0, 0.70, 0.36), strength=20)
WINDOW = Look("window", (0.2, 0.15, 0.1), 0.3, 0, glow=(1.0, 0.56, 0.20), strength=4)
EYE = Look("eye", (0.1, 0.0, 0.0), 0.3, 0, glow=(1.0, 0.05, 0.02), strength=11)
SIGNAL = Look("signal", (0.0, 0.1, 0.1), 0.3, 0, glow=(0.10, 0.85, 1.0), strength=6)

MOUTH = 21.8  # degrees on each side that a mouth takes from the round hearth

DICE = np.random.default_rng(19)


def soot(low=0.55, height=1.2):
    """Darker near the ground."""
    return lambda p: low + (1 - low) * np.clip(p[:, 1] / height, 0, 1)


def lump(m, middle, radius, look, seed, flat=1.0):
    """A stone with a few faces."""
    dice = np.random.default_rng(seed)
    golden = math.pi * (3 - math.sqrt(5))
    count = 14
    points = []
    for k in range(count):
        y = 1 - 2 * (k + 0.5) / count
        r = math.sqrt(1 - y * y)
        points.append(vec(r * math.cos(golden * k), y * flat, r * math.sin(golden * k))
                      * radius * dice.uniform(0.75, 1.12))
    points = np.array(points)
    faces = hull(points)
    flat_points, normals, uv = [], [], []
    for f in faces:
        a, b, c = points[list(f)]
        n = unit(np.cross(b - a, c - a))
        n = n if n @ (a + b + c) > 0 else -n
        flat_points += [a, b, c]
        normals += [n] * 3
        uv += [(p[0] / look.tile, p[2] / look.tile) for p in (a, b, c)]
    m.add(np.array(flat_points) + vec(middle), normals, uv, np.arange(len(flat_points)), look)


def hull(points):
    """Faces of the convex hull of a few points."""
    count = len(points)
    out = []
    for i in range(count):
        for j in range(i + 1, count):
            for k in range(j + 1, count):
                n = np.cross(points[j] - points[i], points[k] - points[i])
                side = (points - points[i]) @ n
                if (side <= 1e-9).all() or (side >= -1e-9).all():
                    out.append((i, j, k))
    return out


# The furnace


def furnace():
    m = Model()
    m.node("furnace")
    m.shade = soot(0.7, 1.5)
    # A step of concrete with an iron edge, open at the two mouths and the two runners.
    m.lathe([(3.75, 0), (3.75, 0.30), (3.65, 0.36), (0, 0.36)], CAST, 8, axis=(0, 1, 0), smooth=10)
    for k in range(8):
        a = math.tau * (k + 0.5) / 8
        with m.at((0, 0, 0), turn(0, math.degrees(a))):
            m.box((0, 0.27, -3.48), (2.6, 0.13, 0.07), HAZARD, 0.01, along=0)
    # Hearth of brick, with bands of iron. It is open at the two mouths.
    for arc in ((MOUTH, 180 - MOUTH), (180 + MOUTH, 360 - MOUTH)):
        m.lathe([(2.30, 0.36), (2.30, 1.0), (2.22, 2.35)], SOOTED, 16, arc=arc, smooth=60)
        m.lathe([(2.26, 0.39), (2.36, 0.41), (2.36, 0.63), (2.26, 0.65)], DARK, 16, arc=arc)
        for k in range(15):
            a = math.radians(arc[0] + 5 + (arc[1] - arc[0] - 10) * k / 14)
            out = vec(-math.sin(a), 0, -math.cos(a))
            m.rivets([out * 2.355 + vec(0, 0.52, 0)], out, 0.036, IRON)
    m.lathe([(2.23, 1.85), (2.33, 1.87), (2.33, 2.09), (2.23, 2.11)], DARK, 32)
    m.rivet_ring((0, 1.98, 0), (0, 1, 0), 2.325, 32, 0.036, IRON)
    chamber(m)
    # Shell of riveted plates, wide at the hips and narrow at the throat.
    shell = [(2.24, 2.35), (2.62, 3.05), (2.62, 3.5), (1.62, 7.2)]
    m.lathe(shell, RUST, 32, smooth=25)
    for (r, y), wide in (((2.30, 2.40), 0.12), ((2.655, 3.28), 0.2), ((2.27, 4.9), 0.1), ((1.90, 6.25), 0.1)):
        m.lathe([(r - 0.12, y - wide), (r + 0.02, y - wide * 0.8), (r + 0.02, y + wide * 0.8),
                 (r - 0.12, y + wide)], DARK, 32)
        m.rivet_ring((0, y, 0), (0, 1, 0), r + 0.015, 36, 0.034, IRON)
    # Ribs that hold the shell.
    for k in range(8):
        a = math.tau * (k + 0.5) / 8
        with m.at((0, 0, 0), turn(0, math.degrees(a))):
            m.prism([(2.60, 3.5), (2.76, 3.5), (1.80, 7.2), (1.60, 7.2)], (0, 0, 0), (0, 0, -1),
                    (0, 1, 0), 0.10, DARK)
            m.box((0, 1.70, -2.62), (0.24, 2.75, 0.24), DARK, 0.02)
            m.box((0, 0.42, -2.62), (0.46, 0.12, 0.46), IRON, 0.02)
    # Glow between the plates, where the heat gets out.
    for k in range(16):
        if k % 8 in (0, 1, 4, 7):
            continue  # the mouths, what is behind the posts beside them, and the runners
        a = math.tau * k / 16
        with m.at((0, 0, 0), turn(0, math.degrees(a))):
            m.box((0, 1.28, -2.265), (0.32, 0.62, 0.05), SLOT, 0.01)
            for x in (-0.12, 0, 0.12):
                m.box((x, 1.28, -2.31), (0.035, 0.70, 0.05), DARK, 0.0)
            m.box((0, 1.66, -2.32), (0.46, 0.09, 0.09), DARK, 0.015)
            m.box((0, 0.90, -2.33), (0.46, 0.09, 0.09), DARK, 0.015)
    # The pipe that brings the wind, and its nozzles.
    m.ring((0, 2.72, 0), (0, 1, 0), 3.12, 0.21, COPPER, 40, 12)
    for k in range(8):
        a = math.tau * (k + 0.25) / 8 + 0.2
        out = vec(math.sin(a), 0, math.cos(a))
        m.pipe([out * 3.12 + vec(0, 2.72, 0), out * 3.05 + vec(0, 2.0, 0), out * 2.2 + vec(0, 1.62, 0)],
               0.09, COPPER, 0.16, 8)
        m.cylinder(out * 3.12 + vec(0, 2.38, 0), out * 3.12 + vec(0, 2.50, 0), 0.15, IRON, 10)
        m.cylinder(out * 3.05 + vec(0, 1.96, 0), out * 3.24 + vec(0, 1.96, 0), 0.075, BRASS, 10)
    # Two mouths, towards +Z and -Z, and two runners for the iron, towards +X and -X.
    for angle in (0, 180):
        with m.at((0, 0, 0), turn(0, angle)):
            mouth(m)
        with m.at((0, 0, 0), turn(0, angle + 90)):
            runner(m)
    # Walkway around the throat.
    m.lathe([(1.45, 7.18), (2.55, 7.18), (2.55, 7.28), (1.45, 7.28)], PLATE, 24, smooth=20)
    m.lathe([(2.53, 7.12), (2.60, 7.12), (2.60, 7.34), (2.53, 7.34)], HAZARD, 24)
    for k in range(12):
        a = math.tau * k / 12
        out = vec(math.cos(a), 0, math.sin(a))
        m.cylinder(out * 2.5 + vec(0, 7.28, 0), out * 2.5 + vec(0, 8.2, 0), 0.03, DARK, 6)
        m.tube([out * 1.75 + vec(0, 6.4, 0), out * 2.45 + vec(0, 7.16, 0)], 0.05, DARK, 6)
    for y in (7.75, 8.2):
        m.ring((0, y, 0), (0, 1, 0), 2.5, 0.032, DARK, 36, 6)
    # Throat with fire in it, and the bell above.
    m.lathe([(1.60, 7.2), (1.42, 8.0), (1.62, 8.5), (1.72, 8.5), (1.72, 8.62), (1.36, 8.62), (1.25, 8.2)],
            DARK, 28, smooth=30)
    m.rivet_ring((0, 8.55, 0), (0, 1, 0), 1.72, 24, 0.035, IRON)
    m.lathe([(1.30, 8.2), (0.7, 8.38), (0, 8.42)], COALS, 24, smooth=60)
    for k in range(4):
        a = math.tau * (k + 0.5) / 4
        out = vec(math.cos(a), 0, math.sin(a))
        m.pipe([out * 1.55 + vec(0, 8.55, 0), out * 1.55 + vec(0, 10.2, 0), out * 0.2 + vec(0, 10.9, 0)],
               0.13, COPPER, 0.4, 10)
    m.cylinder((0, 10.55, 0), (0, 12.6, 0), 0.40, DARK, 16, top=0.32)
    for y in (10.9, 11.7, 12.5):
        m.cylinder((0, y, 0), (0, y + 0.1, 0), 0.45, IRON, 16)
    # Parts that move.
    m.shade = None
    m.node("bell", "furnace", (0, 9.2, 0))
    m.lathe([(0, 9.75), (0.12, 9.75), (0.14, 9.25), (1.0, 8.78), (0, 8.70)], IRON, 24, smooth=30)
    m.cylinder((0, 9.6, 0), (0, 10.7, 0), 0.06, STEEL, 8)
    for name, side in (("wheel left", -1), ("wheel right", 1)):
        at = (side * 2.35, 3.95, 1.75)
        m.node(name, "furnace", at)
        m.gear(at, (side, 0, 0.75), 0.95, 18, 0.16, BRASS if side > 0 else IRON)
        u = unit((side, 0, 0.75))
        m.cylinder(vec(at) - u * 0.7, vec(at) + u * 0.2, 0.09, STEEL, 10)
        for k in range(5):
            a = math.tau * k / 5
            across = vec(0, 1, 0) * math.cos(a) + np.cross(u, (0, 1, 0)) * math.sin(a)
            m.cylinder(vec(at) + across * 0.58 + u * 0.083, vec(at) + across * 0.58 + u * 0.09, 0.15,
                       BLACK, 12)
    axes = {name: unit((s, 0, 0.75)) for name, s in (("wheel left", -1), ("wheel right", 1))}
    m.clip("work", 6, {"bell": lambda s: {"move": (0, 0.22 * math.sin(math.tau * s) ** 3, 0)}}, 49)
    # Wheels turn around a slanted axis, which angles around x, y and z cannot say one by one.
    m.spins = [(name, axis, 1 if name == "wheel left" else -1) for name, axis in axes.items()]
    return m


def furnace_solid():
    """What things bump into: the step and the hearth, much simpler than what is seen."""
    m = Model()
    m.node("solid")
    m.lathe([(3.70, 0), (3.70, 0.33), (0, 0.33)], CAST, 8)
    m.lathe([(2.72, 0.3), (2.72, 9), (0, 9)], CAST, 12)
    return m


def bed(x, z):
    """How high the coal lies in the hearth: a heap in the middle that runs out at the mouths and the walls."""
    r = math.hypot(x, z)
    rough = 0.05 * math.sin(5.1 * x + 1.3) * math.cos(4.3 * z) + 0.03 * math.sin(11 * x - 7 * z)
    return 0.60 + 0.72 * math.exp(-(r / 1.05) ** 2) + rough * min(1, max(0, 2.5 - r))


def chamber(m):
    """What is behind the mouths: a vault of brick with one bed of coal that both of them open to."""
    shade, m.shade = m.shade, None
    m.lathe([(0, 2.34), (1.1, 2.30), (1.7, 2.16), (1.95, 1.9)], LINING, 28, smooth=70)
    for arc in ((MOUTH, 180 - MOUTH), (180 + MOUTH, 360 - MOUTH)):
        m.lathe([(1.95, 1.9), (1.95, 0.36)], LINING, 14, arc=arc)
    # The bed, a little under the lumps that lie on it.
    count, rings = 36, 12
    points, uv, tris = [], [], []
    for ring in range(rings + 1):
        for k in range(count):
            a, r = math.tau * k / count, 2.0 * ring / rings
            x, z = r * math.cos(a), r * math.sin(a)
            points.append((x, bed(x, z) - 0.05, z))
            uv.append((x, z))
    for ring in range(rings):
        for k in range(count):
            a, b = ring * count + k, ring * count + (k + 1) % count
            tris += [(a, b, b + count), (a, b + count, a + count)]
    points = np.array(points)
    normals = []
    for x, _, z in points:
        slope = vec((bed(x - 0.05, z) - bed(x + 0.05, z)) / 0.1, 1, (bed(x, z - 0.05) - bed(x, z + 0.05)) / 0.1)
        normals.append(unit(slope))
    m.add(points, normals, uv, tris, COALS)
    # Under the arches it reaches out to the shelf.
    for side in (-1, 1):
        m.box((0, 0.46, side * 2.2), (1.6, 0.22, 0.75), COALS, 0.03)
    dice = np.random.default_rng(12)
    for k in range(330):
        a, r = dice.uniform(0, math.tau), 1.95 * math.sqrt(dice.random())
        x, z = r * math.cos(a), r * math.sin(a)
        lump(m, (x, bed(x, z) + dice.uniform(-0.03, 0.05), z), dice.uniform(0.07, 0.17), COALS, 1000 + k, 0.8)
    for k in range(56):
        x, z = dice.uniform(-0.72, 0.72), dice.uniform(1.85, 2.62) * (1 if k % 2 else -1)
        lump(m, (x, 0.60 + dice.uniform(-0.02, 0.05), z), dice.uniform(0.06, 0.12), COALS, 2000 + k, 0.8)
    m.shade = shade


def mouth(m):
    """An arch that opens to the chamber, at +Z."""
    curve = [(-0.85 * math.cos(a), 1.35 + 0.62 * math.sin(a)) for a in np.linspace(0, math.pi, 13)]
    # Brick above the arch, up to the shell.
    for (ax, ay), (bx, by) in zip(curve, curve[1:]):
        m.prism([(ax, ay), (bx, by), (bx, 2.37), (ax, 2.37)], (0, 0, 2.08), (1, 0, 0), (0, 1, 0), 0.10, SOOTED)
    # The way through the wall.
    shade, m.shade = m.shade, None
    sides = [(-0.85, 0.36), *curve, (0.85, 0.36)]
    for (ax, ay), (bx, by) in zip(sides, sides[1:]):
        wide = math.hypot(bx - ax, by - ay)
        with m.at(vec((ax + bx) / 2, (ay + by) / 2, 2.06), turn(0, 0, math.degrees(math.atan2(by - ay, bx - ax)))):
            m.box((0, 0.03, 0), (wide + 0.04, 0.12, 0.74), LINING, 0.0)
    m.shade = shade
    # Frame of iron, with rivets.
    outline = [(-0.85, 0.36), (-0.85, 1.35)]
    outline += [(-0.85 * math.cos(a), 1.35 + 0.62 * math.sin(a)) for a in np.linspace(0, math.pi, 13)[1:-1]]
    outline += [(0.85, 1.35), (0.85, 0.36)]
    for (ax, ay), (bx, by) in zip(outline, outline[1:]):
        middle, wide = vec((ax + bx) / 2, (ay + by) / 2, 2.52), math.hypot(bx - ax, by - ay)
        with m.at(middle, turn(0, 0, math.degrees(math.atan2(by - ay, bx - ax)))):
            m.box((0, 0, 0), (wide + 0.05, 0.20, 0.30), IRON, 0.02)
            if wide > 0.5:
                m.rivets([(-wide / 3, 0, 0.15), (0, 0, 0.15), (wide / 3, 0, 0.15)], (0, 0, 1), 0.035, STEEL)
            else:
                m.rivets([(0, 0, 0.15)], (0, 0, 1), 0.035, STEEL)
    # The shelf that coal is thrown on.
    m.box((0, 0.62, 2.95), (1.7, 0.10, 0.80), PLATE, 0.02)
    m.box((0, 0.62, 3.36), (1.78, 0.18, 0.07), HAZARD, 0.015, along=0)
    for x in (-0.7, 0.7):
        m.box((x, 0.46, 3.1), (0.12, 0.30, 0.5), DARK, 0.02)
    # A door on a chain, pulled up.
    m.box((0, 2.28, 2.52), (1.5, 0.36, 0.10), DARK, 0.02)
    for x in (-0.6, 0.6):
        m.cylinder((x, 2.35, 2.52), (x, 3.2, 2.62), 0.022, STEEL, 6)


def runner(m):
    """A channel with liquid iron that ends in a mould, at +Z."""
    for x in (-0.36, 0.36):
        m.box((x, 0.42, 3.05), (0.14, 0.20, 1.7), CAST, 0.03)
        m.box((x, 0.16, 5.0), (0.14, 0.32, 2.4), CAST, 0.03)
    m.box((0, 0.40, 3.1), (0.62, 0.06, 1.8), MELT, 0.0)
    m.box((0, 0.26, 3.96), (0.62, 0.34, 0.08), MELT, 0.0)
    m.box((0, 0.12, 5.0), (0.62, 0.06, 2.3), MELT, 0.0)
    m.box((0, 0.20, 6.2), (1.1, 0.40, 0.20), CAST, 0.03)
    m.box((0, 1.05, 2.42), (0.8, 0.95, 0.30), DARK, 0.04)
    m.cylinder((0, 0.92, 2.5), (0, 0.92, 2.62), 0.22, SLOT, 14)
    m.ring((0, 0.92, 2.60), (0, 0, 1), 0.24, 0.05, IRON, 16, 6)
    m.box((0, 0.68, 2.62), (0.42, 0.40, 0.05), MELT, 0.0)


def ground():
    """The yard: stones inside the high wall, plates around the furnace, cinders outside."""
    m = Model()
    m.node("ground")
    dice = np.random.default_rng(31)
    spots = [(dice.uniform(-26, 26), dice.uniform(-24, 24), dice.uniform(1.5, 5), dice.uniform(0.2, 0.5)) for _ in range(46)]

    def dirt(p):
        out = np.ones(len(p))
        for x, z, r, dark in spots:
            far = np.hypot(p[:, 0] - x, p[:, 2] - z) / r
            out *= 1 - dark * np.exp(-far * far)
        # Soot gathers along the walls.
        edge = np.minimum(27 - np.abs(p[:, 0]), 25 - np.abs(p[:, 2]))
        inner = np.abs(np.maximum(np.abs(p[:, 0]) / 14, np.abs(p[:, 2]) / 12) - 1) * 12
        out *= 0.55 + 0.45 * np.clip(edge / 3, 0, 1)
        out *= np.where(edge > 0, 0.72 + 0.28 * np.clip(inner / 1.6, 0, 1), 1)
        return np.clip(out, 0.25, 1)
    m.shade = dirt

    def field(x0, x1, z0, z1, step, look, y=0.0, leave=None):
        xs, zs = (np.linspace(a, b, max(2, round((b - a) / step) + 1)) for a, b in ((x0, x1), (z0, z1)))
        x, z = np.meshgrid(xs, zs)
        points = np.stack([x.ravel(), np.full(x.size, y), z.ravel()], 1)
        tris = []
        for r in range(len(zs) - 1):
            for c in range(len(xs) - 1):
                if leave and leave((xs[c] + xs[c + 1]) / 2, (zs[r] + zs[r + 1]) / 2):
                    continue
                a = r * len(xs) + c
                tris += [(a, a + 1, a + 1 + len(xs)), (a, a + 1 + len(xs), a + len(xs))]
        m.add(points, np.tile((0.0, 1.0, 0.0), (len(points), 1)), points[:, [0, 2]] / look.tile, tris, look)
    field(-27, 27, -25, 25, 1, SETTS)
    field(-90, 90, -90, 90, 3, SLAG, -0.03)
    # A path of plates through the hall, with an edge of iron.
    field(-2, 2, -12, 12, 1, PLATE, 0.012)
    field(-8, 8, -4, 4, 1, PLATE, 0.013)
    m.shade = None
    for x in (-2, 2):
        for z in (-8, 8):
            m.box((x, 0.012, z), (0.12, 0.036, 8), DARK, 0.01)
    for z in (-4, 4):
        for x in (-5, 5):
            m.box((x, 0.014, z), (6, 0.036, 0.12), DARK, 0.01)
    for x in (-8, 8):
        m.box((x, 0.014, 0), (0.12, 0.036, 8), DARK, 0.01)
    # Rails from the gate in the west to where carts are emptied.
    for z in (19.58, 20.42):
        m.box((-3, 0.03, z), (50, 0.10, 0.08), STEEL, 0.01)
    return m


# Walls


def column():
    """Stands between the pieces of the inner wall, with a lamp on it."""
    m = Model()
    m.node("column")
    m.shade = soot(0.6, 0.8)
    m.box((0, 0.2, 0), (1.0, 0.4, 1.0), CAST, 0.05)
    m.box((0, 1.6, 0), (0.72, 2.5, 0.72), CAST, 0.05)
    m.box((0, 2.92, 0), (0.94, 0.2, 0.94), CAST, 0.05)
    for y in (0.75, 2.35):
        m.box((0, y, 0), (0.80, 0.13, 0.80), DARK, 0.015)
        for angle in range(0, 360, 90):
            with m.at((0, 0, 0), turn(0, angle)):
                m.rivets([(-0.25, y, 0.40), (0.25, y, 0.40)], (0, 0, 1), 0.035, IRON)
    m.box((0, 3.05, 0), (0.42, 0.08, 0.42), DARK, 0.01)
    m.cylinder((0, 3.09, 0), (0, 3.42, 0), 0.13, LAMP, 10, bevel=0.03)
    for k in range(4):
        a = math.tau * (k + 0.5) / 4
        m.cylinder((0.17 * math.cos(a), 3.08, 0.17 * math.sin(a)), (0.17 * math.cos(a), 3.44, 0.17 * math.sin(a)),
                   0.014, DARK, 5)
    m.lathe([(0.30, 3.42), (0.28, 3.47), (0.06, 3.62), (0, 3.62)], DARK, 12, smooth=30)
    return m


def solid_wall():
    """Four metres of wall that nothing gets through."""
    m = Model()
    m.node("wall")
    m.shade = soot(0.6, 0.9)
    m.box((0, 0.3, 0), (4, 0.6, 0.66), CAST, 0.04)
    m.box((0, 1.5, 0), (4, 1.9, 0.42), SOOTED, 0.0, along=0)
    m.box((0, 2.52, 0), (4, 0.2, 0.62), CAST, 0.04)
    for x in (-1.0, 1.0):
        m.box((x, 1.5, 0), (0.16, 1.84, 0.56), DARK, 0.02)
        for side in (-1, 1):
            m.rivets([(x, y, side * 0.28) for y in (0.8, 1.27, 1.74, 2.2)], (0, 0, side), 0.032, IRON)
    m.box((0, 1.5, 0), (2.0, 0.14, 0.52), DARK, 0.02)
    for side in (-1, 1):
        with m.at((0, 0, 0), turn(0, 0 if side > 0 else 180)):
            for a, b in ((-0.95, 0.95), (0.95, -0.95)):
                m.tube([(a, 0.65, 0.24), (b, 2.35, 0.24)], 0.028, DARK, 6)
    return m


def soft_wall():
    """Four metres of brick alone. The engine breaks it, so it has to be one closed block."""
    m = Model()
    m.node("wall")
    m.box((0, 1.15, 0), (3.4, 2.3, 0.40), BRICK, 0.0, along=0)
    return m


def barricade():
    """Boards and iron across a gateway. Comes apart in planks."""
    m = Model()
    m.node("barricade")
    m.box((0, 0.78, 0), (3.2, 1.56, 0.22), WOOD, 0.0, along=0)
    return m


def gateway():
    """An open way through the inner wall."""
    m = Model()
    m.node("gateway")
    m.box((0, 0.02, 0), (4, 0.04, 1.5), PLATE, 0.0)
    for x in (-1.85, 1.85):
        m.box((x, 1.9, 0), (0.3, 3.8, 0.5), DARK, 0.03)
        for side in (-1, 1):
            m.rivets([(x, y, side * 0.25) for y in np.arange(0.4, 3.7, 0.5)], (0, 0, side), 0.035, IRON)
            m.box((x * 0.985, 0.7, side * 0.26), (0.26, 1.3, 0.03), HAZARD, 0.0)
    m.box((0, 3.75, 0), (4.3, 0.44, 0.44), DARK, 0.03)
    m.box((0, 3.75, 0), (3.2, 0.30, 0.50), HAZARD, 0.01, along=0)
    for x in (-1.25, 1.25):
        m.tube([(x * 1.42, 3.0, 0), (x, 3.55, 0)], 0.06, DARK, 6)
    m.cylinder((0, 3.45, 0), (0, 3.55, 0), 0.24, DARK, 14, top=0.10)
    m.ball((0, 3.42, 0), (0.13, 0.10, 0.13), LAMP, 12, 6)
    return m


def yard_wall(number):
    """Eight metres of the high wall around the yard."""
    m = Model()
    m.node("wall")
    m.shade = soot(0.5, 2.0)
    m.box((0, 0.5, 0), (8, 1.0, 1.1), CAST, 0.06, faces="xXYzZ")
    m.box((0, 3.1, -0.05), (8, 4.3, 0.7), BRICK if number % 2 else SOOTED, 0.0, along=0)
    m.box((0, 5.35, 0), (8.1, 0.28, 1.0), CAST, 0.05)
    for x in (-4, 0):
        m.box((x, 2.75, 0.12), (0.8, 5.5, 1.1), CAST, 0.06)
        m.box((x, 5.62, 0.12), (1.0, 0.26, 1.3), CAST, 0.06)
        m.box((x, 1.35, 0.12), (0.88, 0.14, 1.18), DARK, 0.02)
        m.box((x, 4.4, 0.12), (0.88, 0.14, 1.18), DARK, 0.02)
    if number == 0:
        # Blind windows with light behind dirty glass.
        for x in (-2.7, -1.3, 1.3, 2.7):
            m.box((x, 3.4, 0.30), (0.98, 1.9, 0.06), WINDOW, 0.0)
            for y in (2.75, 3.4, 4.05):
                m.box((x, y, 0.35), (1.04, 0.05, 0.06), DARK, 0.0)
            for d in (-0.24, 0.24):
                m.box((x + d, 3.4, 0.35), (0.045, 1.95, 0.06), DARK, 0.0)
            m.box((x, 2.36, 0.40), (1.24, 0.14, 0.26), CAST, 0.02)
            m.box((x, 4.47, 0.36), (1.24, 0.2, 0.16), CAST, 0.02)
    elif number == 1:
        for y, r, look in ((2.1, 0.2, COPPER), (2.75, 0.14, GREEN), (3.2, 0.10, IRON)):
            m.cylinder((-4, y, 0.86), (4, y, 0.86), r, look, 12, caps=(False, False))
            for x in (-3, -1, 1, 3):
                m.cylinder((x - 0.06, y, 0.86), (x + 0.06, y, 0.86), r * 1.35, DARK, 12)
                m.box((x + 0.35, y, 0.62), (0.08, r * 2.2, 0.55), DARK, 0.01)
        m.ring((1.6, 2.1, 1.22), (0, 0, 1), 0.24, 0.03, RED, 18, 6)
        m.cylinder((1.6, 2.1, 0.9), (1.6, 2.1, 1.24), 0.035, STEEL, 8)
        for k in range(3):
            a = math.tau * k / 6
            d = vec(math.cos(a), math.sin(a), 0) * 0.23
            m.cylinder(vec(1.6, 2.1, 1.22) - d, vec(1.6, 2.1, 1.22) + d, 0.018, RED, 6)
    else:
        m.box((2.0, 2.2, 0.36), (2.6, 2.5, 0.10), SHEET, 0.01)
        m.box((-1.9, 1.75, 0.40), (1.5, 1.5, 0.35), GREEN, 0.04)
        m.box((-1.9, 2.55, 0.42), (1.7, 0.09, 0.46), DARK, 0.02)
        for x in (-2.3, -1.9, -1.5):
            m.cylinder((x, 2.6, 0.42), (x, 5.2, 0.42), 0.04, RUBBER, 6)
            m.ball((x, 2.0, 0.58), (0.045, 0.045, 0.03), SIGNAL if x < -2 else LAMP, 8, 4)
        m.pipe([(0.9, 4.6, 0.6), (3.4, 4.6, 0.6), (3.4, 0.9, 0.6)], 0.11, COPPER, flange=IRON)
    return m


def yard_gate():
    """Where the machines come out."""
    m = Model()
    m.node("gate")
    m.shade = soot(0.5, 2.0)
    for x in (-3.2, 3.2):
        m.box((x, 2.9, 0.1), (1.7, 5.8, 1.5), CAST, 0.08)
        m.box((x * 0.80, 2.2, 0.2), (0.24, 4.4, 1.6), HAZARD, 0.02, along=1)
        m.cylinder((x, 5.85, 0.2), (x, 6.25, 0.2), 0.20, EYE, 12, bevel=0.05)
        m.cylinder((x, 6.25, 0.2), (x, 6.36, 0.2), 0.30, DARK, 12, top=0.12)
        m.ring((x, 5.95, 0.2), (0, 1, 0), 0.25, 0.03, DARK, 14, 6)
    m.box((0, 5.15, 0.1), (6.4, 1.5, 1.4), CAST, 0.08)
    m.box((0, 4.50, 0.2), (5.0, 0.22, 1.62), HAZARD, 0.02, along=0)
    m.box((0, 5.25, 0.86), (3.6, 0.78, 0.10), DARK, 0.02)
    m.gear((0, 5.25, 0.98), (0, 0, 1), 0.34, 10, 0.12, BRASS)
    for x in (-1.2, 1.2):
        m.box((x, 5.25, 0.93), (0.9, 0.10, 0.06), EYE, 0.0)
    # A dark passage with a glow at its end.
    m.shade = None
    m.box((0, 2.2, -2.6), (4.9, 4.4, 0.1), BLACK, 0.0)
    for x in (-2.42, 2.42):
        m.box((x, 2.2, -1.4), (0.1, 4.4, 2.5), BLACK, 0.0)
    m.box((0, 4.4, -1.4), (4.9, 0.1, 2.5), BLACK, 0.0)
    m.box((0, 0.02, -1.0), (4.9, 0.04, 3.4), PLATE, 0.0)
    m.box((0, 2.9, -2.52), (3.6, 0.16, 0.05), EMBER, 0.0)
    for x in np.arange(-2.0, 2.1, 0.5):
        m.box((x, 3.9, 0.0), (0.42, 1.0, 0.08), SHEET, 0.0)
    m.box((0, 3.40, 0.0), (4.8, 0.12, 0.16), DARK, 0.01)
    return m


# Things in the yard


def crate():
    m = Model()
    m.node("crate")
    m.box((0, 0.5, 0), (1.0, 1.0, 1.0), WOOD, 0.0)
    return m


def rubble():
    """What fell off a wall of bricks and was never swept up, with some coal."""
    m = Model()
    m.node("rubble")
    dice = np.random.default_rng(8)
    for k in range(34):
        x, z = dice.uniform(-1, 1), 0.42 * abs(dice.normal())
        size = 0.012 + 0.05 * dice.uniform() ** 3
        if k % 5 == 0:
            lump(m, (x, size * 0.3, z), size, COAL, k)
            continue
        around = turn(dice.uniform(-20, 20), dice.uniform(0, 360), dice.uniform(-20, 20))
        with m.at((x, size * 0.35, z), around):
            m.box((0, 0, 0), size * dice.uniform((0.8, 0.5, 0.7), (1.9, 0.9, 1.2)), SOOTED if k % 3 else CAST, 0.0)
    return m


def barrel():
    """Lamp oil. It is a bad idea to stand beside one."""
    m = Model()
    m.node("barrel")
    line = [(0, 0), (0.30, 0), (0.33, 0.03), (0.33, 0.32), (0.352, 0.34), (0.33, 0.36), (0.33, 0.66), (0.352, 0.68),
            (0.33, 0.70), (0.33, 1.0), (0.31, 1.03), (0.29, 1.0), (0, 1.0)]
    m.lathe(line, RED, 20, smooth=30)
    m.lathe([(0.334, 0.42), (0.336, 0.42), (0.336, 0.60), (0.334, 0.60)], HAZARD, 20)
    m.cylinder((0.16, 1.0, 0), (0.16, 1.05, 0), 0.05, BRASS, 8)
    return m


def coal_heap():
    m = Model()
    m.node("bunker")
    m.shade = soot(0.6, 0.8)
    for x in (-1.9, 1.9):
        m.box((x, 0.62, 0), (0.2, 1.24, 2.6), WOOD, 0.02)
        for z in (-1.1, 0, 1.1):
            m.box((x, 0.75, z), (0.30, 1.5, 0.2), DARK, 0.02)
    m.box((0, 0.75, -1.3), (4.0, 1.5, 0.2), WOOD, 0.02)
    m.shade = None
    dice = np.random.default_rng(4)
    m.ball((0, -0.55, -0.35), (1.9, 1.55, 1.35), COAL, 14, 6, (0, 100))
    for k in range(210):
        a, r = dice.uniform(0, math.tau), math.sqrt(dice.random())
        x, z = 1.72 * r * math.cos(a), -0.3 + 1.35 * r * math.sin(a)
        y = max(0.0, -0.35 + 1.55 * math.sqrt(max(0, 1 - (x / 1.95) ** 2 - ((z + 0.35) / 1.5) ** 2)))
        lump(m, (x, y, z), dice.uniform(0.10, 0.22), COAL, k)
    # A shovel, so that everybody sees what this is for.
    m.tube([(1.15, 0.75, 0.95), (1.5, 1.75, 1.35)], 0.03, WOOD, 8)
    m.prism([(-0.16, 0), (0.16, 0), (0.16, 0.36), (0, 0.46), (-0.16, 0.36)], (1.15, 0.78, 0.95), (0.9, 0, -0.3),
            unit((-0.35, -1.0, -0.4)), 0.03, STEEL)
    # A sign with a lamp.
    for x in (-1.9, 1.9):
        m.box((x, 1.65, -1.25), (0.14, 3.3, 0.14), DARK, 0.02)
    m.box((0, 2.95, -1.25), (3.9, 0.62, 0.10), DARK, 0.02)
    m.box((0, 2.95, -1.19), (3.5, 0.10, 0.04), SIGNAL, 0.0)
    for x in (-0.55, 0, 0.55):
        lump(m, (x, 2.99, -1.12), 0.19, COAL, 300 + int(x * 10))
    return m


def bell():
    """Rung to call the next wave."""
    m = Model()
    m.node("post")
    m.box((0, 0.09, 0), (0.9, 0.18, 0.9), CAST, 0.04)
    m.box((-0.42, 1.2, 0), (0.12, 2.2, 0.12), DARK, 0.02)
    m.box((0.42, 1.2, 0), (0.12, 2.2, 0.12), DARK, 0.02)
    m.box((0, 2.34, 0), (1.2, 0.14, 0.18), DARK, 0.02)
    m.box((0, 0.62, 0.0), (0.74, 0.40, 0.05), HAZARD, 0.01, along=0)
    m.cylinder((0, 2.41, 0), (0, 2.56, 0), 0.10, SIGNAL, 10, bevel=0.02)
    m.node("bell", "post", (0, 2.26, 0))
    m.lathe([(0, 2.20), (0.10, 2.18), (0.15, 2.05), (0.18, 1.80), (0.29, 1.62), (0.30, 1.58), (0.26, 1.58),
             (0.15, 1.80), (0, 2.0)], BRASS, 24, smooth=50)
    m.ball((0, 1.60, 0), 0.06, IRON, 10, 6)
    m.cylinder((0, 1.6, 0), (0, 2.0, 0), 0.015, IRON, 6)
    m.clip("ring", 1.6, {"bell": lambda s: {"turn": (38 * math.sin(s * math.tau * 3) * (1 - s) ** 1.5, 0, 0)}})
    m.clip("idle", 1, {"bell": lambda s: {"turn": (0, 0, 0)}}, 2)
    return m


def lamp_post():
    m = Model()
    m.node("lamp")
    m.lathe([(0.26, 0), (0.26, 0.1), (0.15, 0.22), (0.085, 0.9), (0.06, 1.0), (0.055, 3.9), (0, 3.9)], GREEN, 12)
    for y in (1.0, 2.4):
        m.ring((0, y, 0), (0, 1, 0), 0.07, 0.03, DARK, 12, 6)
    m.tube([(0, 3.7, 0), (0, 4.25, -0.12), (0, 4.45, -0.5), (0, 4.38, -0.95)], 0.04, GREEN, 8)
    m.lathe([(0.05, 4.36), (0.12, 4.30), (0.34, 4.12), (0.36, 4.08), (0.30, 4.10), (0, 4.2)], GREEN, 16,
            (0, 0, -0.95))
    m.ball((0, 4.10, -0.95), (0.15, 0.13, 0.15), LAMP, 12, 8)
    return m


def crane():
    """Stands across the hall with a ladle full of iron. The ladle goes from side to side."""
    m = Model()
    m.node("crane")
    m.shade = soot(0.6, 1.5)
    for x in (-11.4, 11.4):
        for z in (-1.3, 1.3):
            m.tube([(x, 0, z), (x, 7.6, z * 0.35)], 0.16, DARK, 8)
            m.box((x, 0.12, z), (0.7, 0.24, 0.7), CAST, 0.04)
        for y in (1.9, 3.8, 5.7):
            w = 1.3 * (1 - 0.65 * y / 7.6)
            m.box((x, y, 0), (0.10, 0.12, 2 * w), DARK, 0.01)
        for y0, y1 in ((0.2, 1.9), (1.9, 3.8), (3.8, 5.7)):
            w0, w1 = (1.3 * (1 - 0.65 * y / 7.6) for y in (y0, y1))
            m.tube([(x, y0, -w0), (x, y1, w1)], 0.035, DARK, 6)
    for z in (-0.5, 0.5):
        m.box((0, 8.3, z), (24.4, 0.14, 0.26), GREEN, 0.02)
        m.box((0, 7.5, z), (24.4, 0.14, 0.26), GREEN, 0.02)
        for k in range(24):
            x = -12 + k
            ends = (7.55, 8.25) if k % 2 else (8.25, 7.55)
            m.tube([(x, ends[0], z), (x + 1, ends[1], z)], 0.035, GREEN, 6)
            m.box((x, 7.9, z), (0.08, 0.72, 0.10), GREEN, 0.0)
    m.box((0, 7.38, 0), (24.4, 0.10, 0.9), HAZARD, 0.0, along=0)
    m.shade = None
    m.node("trolley", "crane", (0, 8.4, 0))
    m.box((0, 8.55, 0), (1.5, 0.36, 1.3), RED, 0.05)
    for x in (-0.5, 0.5):
        for z in (-0.5, 0.5):
            m.cylinder((x, 8.42, z - 0.06), (x, 8.42, z + 0.06), 0.14, STEEL, 12)
    m.cylinder((-0.5, 8.9, 0), (0.5, 8.9, 0), 0.25, IRON, 16)
    m.node("ladle", "trolley", (0, 8.4, 0))
    for x in (-0.62, 0.62):
        m.cylinder((x * 0.5, 8.6, 0), (x, 5.75, 0), 0.025, STEEL, 6)
    m.box((0, 5.75, 0), (1.5, 0.12, 0.14), DARK, 0.02)
    for x in (-0.70, 0.70):
        m.box((x, 5.25, 0), (0.07, 1.1, 0.14), DARK, 0.01)
    m.lathe([(0, 3.95), (0.46, 3.95), (0.52, 4.05), (0.66, 5.15), (0.72, 5.18), (0.72, 5.28), (0.60, 5.28), (0.56, 5.0)],
            DARK, 20, smooth=30)
    m.lathe([(0.60, 5.12), (0, 5.12)], MELT, 20)
    for y in (4.3, 4.95):
        m.rivet_ring((0, y, 0), (0, 1, 0), 0.55 + (y - 4.05) * 0.127, 16, 0.03, IRON)
    m.clip("work", 48, {"trolley": lambda s: {"move": (7.2 * math.sin(s * math.tau), 0, 0)},
                        "ladle": lambda s: {"turn": (0, 0, 2.2 * math.sin(s * math.tau * 12))}}, 193)
    return m


def cart():
    """A waggon with ore on a piece of track."""
    m = Model()
    m.node("cart")
    for z in (-0.42, 0.42):
        m.box((0, 0.08, z), (7.0, 0.12, 0.08), IRON, 0.01)
    for x in np.arange(-3.2, 3.3, 0.8):
        m.box((x, 0.03, 0), (0.22, 0.06, 1.4), WOOD, 0.01)
    for x in (-0.55, 0.55):
        for z in (-0.42, 0.42):
            m.cylinder((x, 0.36, z - 0.06), (x, 0.36, z + 0.06), 0.24, IRON, 16)
            m.cylinder((x, 0.36, z - 0.09), (x, 0.36, z + 0.09), 0.07, STEEL, 8)
        m.cylinder((x, 0.36, -0.42), (x, 0.36, 0.42), 0.04, DARK, 8)
    m.box((0, 0.56, 0), (1.9, 0.14, 0.9), DARK, 0.02)
    side = [(-0.75, 0.62), (0.75, 0.62), (1.05, 1.42), (-1.05, 1.42)]
    m.prism(side, (0, 0, 0), (1, 0, 0), (0, 1, 0), 1.1, RUST)
    m.box((0, 1.42, 0), (2.2, 0.08, 1.2), DARK, 0.02)
    dice = np.random.default_rng(8)
    ore = Look("ore", (0.22, 0.12, 0.09), 0.9)
    for k in range(26):
        x, z = dice.uniform(-0.85, 0.85), dice.uniform(-0.42, 0.42)
        lump(m, (x, 1.46 + 0.18 * (1 - (x / 0.9) ** 2), z), dice.uniform(0.13, 0.22), ore, 500 + k)
    return m


def ingots():
    """Finished iron, still warm on top."""
    m = Model()
    m.node("ingots")
    for x in (-0.7, 0.7):
        m.box((x, 0.06, 0), (0.18, 0.12, 1.5), WOOD, 0.01)
    for row, count in enumerate((5, 4, 3)):
        for k in range(count):
            z = (k - (count - 1) / 2) * 0.30
            y = 0.12 + row * 0.19
            shape = [(-0.13, 0), (0.13, 0), (0.10, 0.17), (-0.10, 0.17)]
            look = EMBER if (row, k) in ((2, 1), (2, 0)) else IRON
            m.prism(shape, (0, y, z), (0, 0, 1), (0, 1, 0), 1.9, look)
    return m


# Behind the wall


def stack():
    """A high chimney."""
    m = Model()
    m.node("stack")
    m.lathe([(2.0, 0), (2.0, 1.4), (1.75, 1.7), (1.55, 1.7), (1.05, 21), (1.25, 21.3), (1.25, 22.0), (0.95, 22.0),
             (0.85, 21.2)], SOOTED, 20, smooth=30)
    for y in np.arange(4, 21, 3.4):
        r = 1.55 - 0.5 * (y - 1.7) / 19.3
        m.lathe([(r, y), (r + 0.05, y + 0.02), (r + 0.05, y + 0.18), (r, y + 0.2)], DARK, 20)
    m.lathe([(0.9, 21.6), (0, 21.6)], EMBER, 16)
    return m


def hall():
    """A works building with a saw roof and lit windows."""
    m = Model()
    m.node("hall")
    m.shade = soot(0.5, 4)
    m.box((0, 4, 0), (20, 8, 10), SOOTED, 0.0, along=0)
    m.box((0, 8.1, 0), (20.4, 0.3, 10.4), CAST, 0.05)
    for k in range(4):
        x = -7.5 + k * 5
        m.prism([(-2.5, 8.2), (2.5, 8.2), (-2.4, 11.2)], (x, 0, 0), (1, 0, 0), (0, 1, 0), 10, SHEET)
        m.box((x - 2.47, 9.6, 0), (0.06, 2.2, 9.0), WINDOW, 0.0)
        for z in np.arange(-4.5, 4.6, 1.5):
            m.box((x - 2.5, 9.6, z), (0.08, 2.3, 0.10), DARK, 0.0)
    for side in (-1, 1):
        for x in np.arange(-8.75, 9, 2.5):
            for y in (2.4, 5.7):
                m.box((x, y, side * 5.0), (1.3, 2.2, 0.08), WINDOW, 0.0)
                m.box((x, y, side * 5.05), (0.07, 2.2, 0.06), DARK, 0.0)
                for d in (-0.55, 0.2):
                    m.box((x, y + d, side * 5.05), (1.3, 0.07, 0.06), DARK, 0.0)
        for x in np.arange(-10, 11, 5.0):
            m.box((x, 4, side * 5.05), (0.6, 8, 0.4), SOOTED, 0.0)
    return m


def tank():
    """A gas holder in its frame."""
    m = Model()
    m.node("tank")
    m.lathe([(4.0, 0), (4.0, 6.5), (3.8, 6.8), (0, 8.0)], GREEN, 32, smooth=30)
    for y in (0.3, 2.3, 4.3, 6.4):
        m.lathe([(4.0, y), (4.08, y + 0.03), (4.08, y + 0.2), (4.0, y + 0.23)], DARK, 32)
    for k in range(10):
        a = math.tau * k / 10
        x, z = 4.6 * math.cos(a), 4.6 * math.sin(a)
        m.box((x, 5, z), (0.22, 10, 0.22), DARK, 0.0)
    for y in (3.4, 6.7, 9.9):
        m.ring((0, y, 0), (0, 1, 0), 4.6, 0.09, DARK, 30, 6)
    return m


def tower():
    """A winding tower with a wheel that turns."""
    m = Model()
    m.node("tower")
    for x in (-1.6, 1.6):
        for z in (-1.6, 1.6):
            m.tube([(x * 1.5, 0, z * 1.5), (x * 0.6, 13, z * 0.6)], 0.2, DARK, 6)
    for y in np.arange(1.5, 13, 2.3):
        w = 2.4 - 1.44 * y / 13
        for s in (-1, 1):
            m.box((0, y, s * w), (2 * w, 0.14, 0.14), DARK, 0.0)
            m.box((s * w, y, 0), (0.14, 0.14, 2 * w), DARK, 0.0)
            m.tube([(-w, y, s * w), (w * 0.88, y + 2.2, s * w * 0.88)], 0.06, DARK, 5)
    m.box((0, 13.1, 0), (3.2, 0.25, 3.2), PLATE, 0.03)
    m.box((0, 13.2, 1.7), (0.3, 0.3, 0.3), EYE, 0.05)
    m.node("wheel", "tower", (0, 14.6, 0))
    m.ring((0, 14.6, 0), (0, 0, 1), 1.55, 0.13, IRON, 28, 6)
    for k in range(8):
        a = math.tau * k / 8
        m.cylinder((0, 14.6, 0), (1.5 * math.cos(a), 14.6 + 1.5 * math.sin(a), 0), 0.05, IRON, 6)
    m.cylinder((0, 14.6, -0.4), (0, 14.6, 0.4), 0.2, IRON, 12)
    m.clip("work", 9, {"wheel": lambda s: {"turn": (0, 0, 360 * s)}}, 37)
    return m


# Guns


def turret_base(ready):
    m = Model()
    m.node("base")
    m.lathe([(0.85, 0), (0.85, 0.16), (0.75, 0.22), (0, 0.22)], CAST, 8, smooth=10)
    if not ready:
        # A foundation that waits for a gun.
        m.ring((0, 0.24, 0), (0, 1, 0), 0.48, 0.05, IRON, 20, 6)
        for k in range(6):
            a = math.tau * k / 6
            m.cylinder((0.48 * math.cos(a), 0.2, 0.48 * math.sin(a)), (0.48 * math.cos(a), 0.42, 0.48 * math.sin(a)),
                       0.035, STEEL, 6)
        m.box((0, 0.25, 0), (0.5, 0.05, 0.5), HAZARD, 0.0)
        return m
    m.lathe([(0.52, 0.22), (0.42, 0.34), (0.30, 0.95), (0.44, 1.05), (0.44, 1.16), (0, 1.16)], TEAL, 16)
    m.rivet_ring((0, 0.24, 0), (0, 1, 0), 0.62, 8, 0.05, IRON, False)
    m.pipe([(0.5, 0.1, 0.5), (0.5, 0.6, 0.5), (0.22, 0.75, 0.22)], 0.055, COPPER, 0.12, 8)
    m.ring((0, 1.1, 0), (0, 1, 0), 0.45, 0.04, BRASS, 20, 6)
    return m


def turret_gun():
    m = Model()
    m.node("gun", at=(0, 0, 0))
    m.box((0, 0.24, 0.05), (0.52, 0.46, 0.62), TEAL, 0.07)
    m.box((0, 0.10, -0.1), (0.72, 0.12, 0.42), DARK, 0.03)
    m.cylinder((-0.36, 0.26, 0), (0.36, 0.26, 0), 0.14, BRASS, 14)
    m.cylinder((0, 0.62, 0.30), (0, 0.18, 0.44), 0.16, COPPER, 14, bevel=0.03)
    m.box((0, 0.40, -0.27), (0.20, 0.06, 0.04), SIGNAL, 0.0)
    m.prism([(-0.55, -0.02), (-0.34, -0.02), (-0.34, 0.55), (-0.5, 0.5)], (0, 0, -0.28), (1, 0, 0), (0, 1, 0), 0.05, TEAL)
    m.prism([(0.34, -0.02), (0.55, -0.02), (0.5, 0.5), (0.34, 0.55)], (0, 0, -0.28), (1, 0, 0), (0, 1, 0), 0.05, TEAL)
    m.node("barrel", "gun", (0, 0.24, -0.2))
    for x in (-0.11, 0.11):
        m.cylinder((x, 0.24, -0.2), (x, 0.24, -1.05), 0.055, DARK, 10)
        m.cylinder((x, 0.24, -0.95), (x, 0.24, -1.15), 0.08, STEEL, 10)
        for z in (-0.4, -0.55, -0.7):
            m.cylinder((x, 0.24, z), (x, 0.24, z - 0.05), 0.085, BRASS, 10)
    m.clip("fire", 0.16, {"barrel": lambda s: {"move": (0, 0, 0.17 * (1 - s) ** 2 * min(1, s * 8))}}, 9)
    m.clip("idle", 1, {"barrel": lambda s: {"move": (0, 0, 0)}}, 2)
    return m


# What a worker has in their hands: things of their own, whose origin is the joint they hang on. The workers themselves
# are in make_workers.py.

GUN_AT, LOAD_AT = vec(0.16, 1.17, -0.20), vec(0, 1.05, -0.42)


def rivet_gun():
    m = Model()
    m.node("gun")
    with m.at(-GUN_AT):
        m.box((0.16, 1.165, -0.26), (0.085, 0.13, 0.34), DARK, 0.02)
        m.box((0.16, 1.06, -0.18), (0.05, 0.14, 0.07), LEATHER, 0.015)
        m.cylinder((0.16, 1.03, -0.39), (0.16, 1.11, -0.39), 0.024, LEATHER, 12, bevel=0.006)
        m.cylinder((0.16, 1.25, -0.16), (0.16, 1.25, -0.36), 0.038, COPPER, 12, bevel=0.01)
        m.box((0.16, 1.22, -0.44), (0.02, 0.012, 0.10), SIGNAL, 0.004)
        m.cylinder((0.16, 1.18, -0.40), (0.16, 1.18, -0.70), 0.036, BARREL, 12)
        m.cylinder((0.16, 1.18, -0.66), (0.16, 1.18, -0.78), 0.052, BARREL, 12, bevel=0.01)
        for z in (-0.46, -0.52, -0.58):
            m.cylinder((0.16, 1.18, z), (0.16, 1.18, z - 0.025), 0.054, BRASS, 12)
    return m


def hod():
    """A tray of coal."""
    m = Model()
    m.node("hod")
    with m.at(-LOAD_AT):
        m.prism([(-0.17, -0.10), (0.17, -0.10), (0.24, 0.10), (-0.24, 0.10)], (0, 1.05, -0.42), (1, 0, 0), (0, 1, 0), 0.32, DARK)
        for k in range(9):
            x, z = (k % 3 - 1) * 0.13, (k // 3 - 1) * 0.09
            lump(m, (x, 1.18 + 0.03 * (k % 2), -0.42 + z), 0.085, COAL, 700 + k)
    return m


# Machines


def swing(degrees, shift=0.0, rest=0.0):
    return lambda s: rest + degrees * math.sin(math.tau * (s + shift))


def scrapper():
    """Small and quick, with a saw in front."""
    m = Model(skinned=True)
    m.node("body", at=(0, 0.52, 0))
    hull = [(-0.62, 0.42), (-0.50, 0.30), (0.45, 0.32), (0.58, 0.50), (0.42, 0.80), (-0.10, 0.90), (-0.48, 0.66)]
    m.prism(hull, (0, 0, 0), (0, 0, 1), (0, 1, 0), 0.56, RUST)
    m.prism([(x * 0.92, 0.6 + (y - 0.6) * 0.80) for x, y in hull], (0, 0.0, 0), (0, 0, 1), (0, 1, 0), 0.74, DARK)
    for side in (-1, 1):
        m.rivets([(side * 0.37, y, z) for y, z in ((0.45, -0.4), (0.68, -0.2), (0.70, 0.25), (0.45, 0.35))], (side, 0, 0), 0.03, IRON)
        m.pipe([(side * 0.16, 0.78, 0.35), (side * 0.16, 1.05, 0.42), (side * 0.16, 1.12, 0.62)], 0.05, COPPER, 0.08, 8)
        # Eyes on short stalks.
        m.cylinder((side * 0.17, 0.72, -0.34), (side * 0.17, 0.80, -0.50), 0.085, DARK, 10)
        m.ball((side * 0.17, 0.80, -0.505), 0.068, EYE, 10, 6)
    m.box((0, 0.90, 0.02), (0.30, 0.10, 0.34), HAZARD, 0.02)
    m.box((0, 0.56, 0.56), (0.34, 0.16, 0.05), EMBER, 0.0)
    m.node("arm", "body", (0, 0.50, -0.42))
    m.box((-0.13, 0.46, -0.66), (0.06, 0.12, 0.60), IRON, 0.02)
    m.box((0.13, 0.46, -0.66), (0.06, 0.12, 0.60), IRON, 0.02)
    m.node("saw", "arm", (0, 0.45, -0.92))
    teeth = []
    for k in range(18):
        a = math.tau * k / 18
        teeth += [(0.27 * math.cos(a), 0.27 * math.sin(a)), (0.35 * math.cos(a + 0.12), 0.35 * math.sin(a + 0.12))]
    m.prism(teeth, (0, 0.45, -0.92), (0, 0, 1), (0, 1, 0), 0.03, STEEL)
    m.cylinder((-0.17, 0.45, -0.92), (0.17, 0.45, -0.92), 0.07, BRASS, 10)
    legs = []
    for x, z, name in ((-1, -1, "a"), (1, -1, "b"), (-1, 1, "c"), (1, 1, "d")):
        hip = vec(x * 0.34, 0.56, z * 0.30)
        knee = hip + vec(x * 0.36, 0.22, z * 0.16)
        foot = vec(knee[0] + x * 0.12, 0, knee[2] + z * 0.10)
        m.node(f"leg {name}", "body", hip)
        m.ball(hip, 0.10, IRON, 10, 6)
        m.tube([hip, knee], [0.06, 0.05], DARK, 8)
        m.cylinder(hip + (knee - hip) * 0.2 + vec(0, -0.05, 0), hip + (knee - hip) * 0.85 + vec(0, -0.05, 0), 0.022, STEEL, 6)
        m.node(f"shin {name}", f"leg {name}", knee)
        m.ball(knee, 0.075, BRASS, 10, 6)
        m.tube([knee, knee + (foot - knee) * 0.55, foot], [0.055, 0.045, 0.012], IRON, 8)
        legs.append((name, x, z))

    def walk(speed, reach):
        moves = {"body": lambda s: {"move": (0, 0.025 * math.sin(math.tau * 2 * s), 0), "turn": (0, 0, 2.5 * math.sin(math.tau * s))}}
        for name, x, z in legs:
            shift = 0.0 if x * z > 0 else 0.5

            def leg(s, shift=shift, x=x):
                p = math.tau * (s + shift)
                return {"turn": (0, reach * math.sin(p) * x, 16 * x * max(0, math.cos(p)))}
            moves[f"leg {name}"] = leg
        moves["saw"] = lambda s: {"turn": (-360 * s, 0, 0)}
        return moves
    m.clip("walk", 0.42, walk(1, 24), 17)
    m.clip("idle", 1.2, {"body": lambda s: {"move": (0, 0.015 * math.sin(math.tau * s), 0)}, "saw": lambda s: {"turn": (-360 * s, 0, 0)}}, 17)

    def bite(s):
        return math.sin(math.pi * min(1, s * 1.4)) ** 2
    m.clip("attack", 0.6, {"body": lambda s: {"move": (0, 0.05 * bite(s), -0.16 * bite(s)), "turn": (7 * bite(s), 0, 0)},
                           "arm": lambda s: {"turn": (22 * bite(s) - 6, 0, 0)}, "saw": lambda s: {"turn": (-1080 * s, 0, 0)}}, 25)
    return m


def breaker():
    """Slow and heavy. Its head goes through walls, its fire is open at the back."""
    m = Model(skinned=True)
    m.node("body", at=(0, 0.9, 0))
    m.box((0, 0.86, 0.05), (1.10, 0.62, 2.1), RUST, 0.06)
    m.box((0, 1.10, -0.70), (1.24, 0.72, 0.70), DARK, 0.08)
    m.box((0, 1.20, -1.06), (0.80, 0.14, 0.06), BLACK, 0.01)
    for x in (-0.22, 0.22):
        m.box((x, 1.20, -1.09), (0.22, 0.07, 0.03), EYE, 0.01)
    m.cylinder((0, 1.36, -0.32), (0, 1.36, 0.98), 0.44, IRON, 20, bevel=0.06)
    for z in (-0.10, 0.34, 0.78):
        m.cylinder((0, 1.36, z - 0.04), (0, 1.36, z + 0.04), 0.465, BRASS, 20)
    m.rivet_ring((0, 1.36, 0.12), (0, 0, 1), 0.44, 14, 0.032, STEEL)
    # The open fire, where rivets hurt it most.
    m.cylinder((0, 1.36, 0.97), (0, 1.36, 1.03), 0.33, FIRE, 18)
    m.ring((0, 1.36, 1.03), (0, 0, 1), 0.35, 0.05, DARK, 18, 6)
    for k in range(4):
        m.box((0, 1.12 + k * 0.16, 1.06), (0.66, 0.035, 0.035), DARK, 0.0)
    m.cylinder((0.0, 1.75, 0.0), (0.0, 2.32, 0.0), 0.12, DARK, 12, top=0.15)
    m.cylinder((0.0, 2.26, 0.0), (0.0, 2.36, 0.0), 0.19, IRON, 12)
    for x in (-0.36, 0.36):
        m.pipe([(x, 1.52, 0.45), (x * 1.7, 1.52, 0.45), (x * 1.7, 0.95, 0.45)], 0.05, COPPER, 0.09, 8)
        m.box((x * 1.5, 1.02, -1.0), (0.12, 0.5, 0.10), HAZARD, 0.01)
    # Tracks.
    for side in (-1, 1):
        x = side * 0.80
        outline = [(-0.75 + 0.40 * math.cos(a), 0.42 + 0.40 * math.sin(a)) for a in np.linspace(math.pi / 2, 3 * math.pi / 2, 9)]
        outline += [(0.75 + 0.40 * math.cos(a), 0.42 + 0.40 * math.sin(a)) for a in np.linspace(-math.pi / 2, math.pi / 2, 9)]
        m.prism(outline, (x, 0, 0.05), (0, 0, 1), (0, 1, 0), 0.40, RUBBER)
        for k in range(26):
            s = k / 26 * (3.0 + 2.513)
            if s < 1.5:
                z, y, a = -0.75 + s, 0.82, 0
            elif s < 1.5 + 1.2566:
                t = (s - 1.5) / 0.40
                z, y, a = 0.75 + 0.40 * math.sin(t), 0.42 + 0.40 * math.cos(t), t
            elif s < 3.0 + 1.2566:
                z, y, a = 0.75 - (s - 2.7566), 0.02, 0
            else:
                t = (s - 4.2566) / 0.40
                z, y, a = -0.75 - 0.40 * math.sin(t), 0.42 - 0.40 * math.cos(t), t
            with m.at((x, y, z + 0.05), turn(math.degrees(a))):
                m.box((0, 0, 0), (0.46, 0.05, 0.10), IRON, 0.01)
        m.box((side * 0.80, 0.93, 0.05), (0.50, 0.07, 1.7), DARK, 0.02)
        for k, z in enumerate((-0.70, 0.05, 0.80)):
            m.node(f"wheel {side} {k}", "body", (side * 0.98, 0.42, z))
            m.gear((side * 1.0, 0.42, z), (1, 0, 0), 0.31, 10, 0.07, IRON, tooth=0.10)
    # The head.
    m.node("ram", "body", (0, 0.78, -1.0))
    for x in (-0.34, 0.34):
        m.cylinder((x, 0.78, -0.7), (x, 0.78, -1.32), 0.08, STEEL, 12)
        m.cylinder((x, 0.78, -0.7), (x, 0.78, -1.08), 0.12, BRASS, 12)
    wedge = [(-0.44, 0.0), (0.44, 0.0), (0.30, 0.18), (-0.30, 0.18)]
    m.prism(wedge, (0, 0.78, -1.30), (0, 1, 0), (0, 0, -1), 1.56, HAZARD)
    for x in (-0.55, 0, 0.55):
        m.cylinder((x, 0.78, -1.46), (x, 0.78, -1.74), 0.11, STEEL, 10, top=0.01, caps=(True, False))

    def wheels(s):
        return {"turn": (-36 * 2 * s, 0, 0)}
    rolling = {f"wheel {side} {k}": wheels for side in (-1, 1) for k in range(3)}
    m.clip("walk", 0.5, {**rolling, "body": lambda s: {"move": (0, 0.012 * math.sin(math.tau * 2 * s), 0), "turn": (0.5 * math.sin(math.tau * s), 0, 0)}}, 13)
    m.clip("idle", 0.4, {"body": lambda s: {"move": (0, 0.008 * math.sin(math.tau * s), 0)}}, 9)
    m.clip("wind", 0.9, {"ram": lambda s: {"move": (0, 0, 0.30 * min(1, s * 1.2) + 0.012 * math.sin(s * 80))},
                         "body": lambda s: {"turn": (-2.5 * s, 0, 0.6 * math.sin(s * 70))}}, 23)
    m.clip("attack", 0.5, {"ram": lambda s: {"move": (0, 0, 0.30 - 0.75 * min(1, s * 7) + 0.45 * max(0, s * 1.3 - 0.3))},
                           "body": lambda s: {"turn": (3.5 * math.sin(math.pi * min(1, s * 2)), 0, 0)}}, 21)
    return m


def spitter():
    """Keeps its distance and throws liquid slag."""
    m = Model(skinned=True)
    m.node("body", at=(0, 1.1, 0))
    pot = [(0, 0.78), (0.26, 0.80), (0.48, 1.0), (0.56, 1.28), (0.52, 1.50), (0.58, 1.52), (0.58, 1.60), (0.46, 1.60), (0.42, 1.46)]
    m.lathe(pot, IRON, 20, smooth=35)
    m.lathe([(0.46, 1.50), (0, 1.50)], MELT, 18)
    m.lathe([(0.57, 1.18), (0.60, 1.20), (0.60, 1.32), (0.57, 1.34)], HAZARD, 20)
    m.rivet_ring((0, 1.56, 0), (0, 1, 0), 0.58, 14, 0.03, BRASS)
    m.box((0, 1.12, -0.50), (0.42, 0.26, 0.16), DARK, 0.04)
    m.ball((0, 1.13, -0.58), (0.10, 0.09, 0.05), EYE, 12, 6)
    for x in (-0.15, 0.15):
        m.ball((x, 1.07, -0.575), 0.035, EYE, 8, 5)
    m.cylinder((0.0, 0.98, 0.42), (0.0, 1.30, 0.62), 0.14, COPPER, 12, bevel=0.03)
    m.node("barrel", "body", (0, 1.55, 0.05))
    with m.at((0, 1.55, 0.05), turn(-48)):
        m.cylinder((0, 0, 0.18), (0, 0, -0.62), 0.17, DARK, 14, top=0.13)
        m.cylinder((0, 0, -0.50), (0, 0, -0.68), 0.19, IRON, 14, bevel=0.03)
        m.cylinder((0, 0, -0.675), (0, 0, -0.69), 0.12, FIRE, 12)
        for z in (0.0, -0.2, -0.36):
            m.cylinder((0, 0, z), (0, 0, z - 0.05), 0.20 - 0.1 * abs(z) , BRASS, 14)
    for x in (-0.24, 0.24):
        m.box((x, 1.56, 0.05), (0.07, 0.26, 0.22), DARK, 0.02)
    legs = []
    for k in range(3):
        a = math.tau * k / 3 + math.pi
        out = vec(math.sin(a), 0, math.cos(a))
        hip, knee, foot = out * 0.42 + vec(0, 0.98, 0), out * 0.92 + vec(0, 1.12, 0), out * 1.05
        m.node(f"leg {k}", "body", hip)
        m.ball(hip, 0.12, DARK, 10, 6)
        m.tube([hip, knee], [0.075, 0.06], RUST, 8)
        m.node(f"shin {k}", f"leg {k}", knee)
        m.ball(knee, 0.095, BRASS, 10, 6)
        m.tube([knee, foot + vec(0, 0.10, 0)], [0.065, 0.045], IRON, 8)
        m.cylinder(foot, foot + vec(0, 0.10, 0), 0.13, DARK, 10, top=0.07)
        legs.append((k, out))

    def leg(out, shift):
        across = np.cross((0, 1, 0), out)

        def move(s):
            p = math.tau * (s + shift)
            lift, reach = 20 * max(0, math.cos(p)), 15 * math.sin(p)
            return {"turn": tuple(-across * lift + vec(0, reach, 0))}
        return move
    m.clip("walk", 0.9, {"body": lambda s: {"move": (0, 0.03 * math.sin(math.tau * 3 * s), 0), "turn": (2 * math.sin(math.tau * s), 0, 2 * math.cos(math.tau * s))},
                         **{f"leg {k}": leg(out, k / 3) for k, out in legs}}, 25)
    m.clip("idle", 2, {"body": lambda s: {"move": (0, 0.02 * math.sin(math.tau * s), 0)}}, 13)
    m.clip("attack", 0.9, {"body": lambda s: {"move": (0, -0.16 * math.sin(math.pi * min(1, s * 1.8)), 0)},
                           "barrel": lambda s: {"move": (0, -0.16 * max(0, 1 - abs(s - 0.5) * 5), 0.16 * max(0, 1 - abs(s - 0.5) * 5)),
                                                "turn": (-8 * math.sin(math.pi * s), 0, 0)}}, 25)
    return m


def colossus():
    """The last one: a crucible that walks."""
    m = Model(skinned=True)
    m.node("hips", at=(0, 2.0, 0))
    m.box((0, 2.0, 0), (1.15, 0.42, 0.75), DARK, 0.08)
    m.cylinder((-0.75, 1.95, 0), (0.75, 1.95, 0), 0.22, BRASS, 14, bevel=0.03)
    m.cylinder((0, 2.1, 0), (0, 2.75, 0), 0.40, BLACK, 16)
    m.node("chest", "hips", (0, 2.25, 0))
    m.lathe([(0.45, 2.2), (0.72, 2.35), (0.98, 2.85), (1.02, 3.3), (0.85, 3.7), (0.6, 3.85), (0, 3.9)], RUST, 20, smooth=35)
    for y, r in ((2.42, 0.80), (2.92, 1.02), (3.52, 0.98)):
        m.lathe([(r - 0.08, y - 0.08), (r + 0.02, y - 0.06), (r + 0.02, y + 0.06), (r - 0.08, y + 0.08)], DARK, 20)
        m.rivet_ring((0, y, 0), (0, 1, 0), r + 0.015, 18, 0.04, STEEL)
    # Its fire, behind bars, in front and at the back.
    for angle in (0, 180):
        with m.at((0, 0, 0), turn(0, angle)):
            m.box((0, 3.18, -0.93), (0.92, 0.52, 0.16), MELT, 0.02)
            for x in np.arange(-0.4, 0.41, 0.2):
                m.box((x, 3.18, -1.03), (0.05, 0.62, 0.06), DARK, 0.01)
            m.box((0, 3.50, -1.0), (1.12, 0.12, 0.16), DARK, 0.03)
            m.box((0, 2.86, -1.0), (1.12, 0.12, 0.16), DARK, 0.03)
    for x in (-0.5, 0.5):
        m.cylinder((x, 3.6, 0.42), (x, 4.75, 0.55), 0.15, DARK, 12, top=0.19)
        m.cylinder((x, 4.66, 0.54), (x, 4.78, 0.555), 0.24, IRON, 12)
    m.box((0, 2.62, -0.84), (0.7, 0.16, 0.2), HAZARD, 0.02)
    m.node("head", "chest", (0, 3.85, -0.2))
    m.box((0, 4.05, -0.30), (0.62, 0.46, 0.66), DARK, 0.09)
    m.box((0, 4.10, -0.64), (0.50, 0.10, 0.04), EYE, 0.01)
    m.box((0, 3.90, -0.62), (0.44, 0.16, 0.10), IRON, 0.02)
    m.cylinder((0, 4.28, -0.3), (0, 4.42, -0.3), 0.14, HAZARD, 10)
    for s, end in ((-1, "l"), (1, "r")):
        hip, knee, foot = vec(s * 0.52, 1.95, 0), vec(s * 0.60, 1.08, -0.12), vec(s * 0.60, 0.20, 0.02)
        m.node(f"leg {end}", "hips", hip)
        m.tube([hip, knee], [0.25, 0.20], IRON, 12)
        m.box((s * 0.60, 1.55, -0.20), (0.36, 0.56, 0.16), RUST, 0.05)
        m.node(f"shin {end}", f"leg {end}", knee)
        m.cylinder(knee - vec(0.24, 0, 0), knee + vec(0.24, 0, 0), 0.20, BRASS, 14, bevel=0.03)
        m.tube([knee, foot], [0.18, 0.24], DARK, 12)
        m.box((s * 0.60, 0.68, -0.20), (0.42, 0.62, 0.14), HAZARD, 0.04)
        m.cylinder((s * 0.60, 1.0, 0.20), (s * 0.60, 0.4, 0.20), 0.05, STEEL, 8)
        m.node(f"foot {end}", f"shin {end}", foot)
        m.box((s * 0.60, 0.14, -0.10), (0.66, 0.28, 1.0), DARK, 0.07)
        for x in (-0.2, 0, 0.2):
            m.box((s * 0.60 + x, 0.12, -0.62), (0.14, 0.18, 0.16), IRON, 0.03)
        top, elbow, hand = vec(s * 1.05, 3.45, 0), vec(s * 1.45, 2.62, 0.05), vec(s * 1.45, 1.55, -0.28)
        m.node(f"arm {end}", "chest", top)
        m.ball(top, 0.34, RUST, 14, 8)
        m.ring(top, (s, 0, 0), 0.32, 0.05, BRASS, 18, 6)
        m.tube([top, elbow], [0.18, 0.15], IRON, 10)
        m.node(f"fore {end}", f"arm {end}", elbow)
        m.ball(elbow, 0.20, BRASS, 12, 8)
        m.tube([elbow, hand], [0.15, 0.20], DARK, 10)
        m.cylinder(elbow + vec(0, -0.1, 0.17), hand + vec(0, 0.3, 0.17), 0.045, STEEL, 8)
        m.box(hand + vec(0, -0.22, 0), (0.62, 0.62, 0.86), IRON, 0.08)
        m.box(hand + vec(0, -0.22, 0), (0.68, 0.18, 0.92), HAZARD, 0.03)

    def walk():
        moves = {"hips": lambda s: {"move": (0.10 * math.sin(math.tau * s), 0.08 * math.cos(math.tau * 2 * s) - 0.08, 0), "turn": (3, 5 * math.sin(math.tau * s), -3 * math.sin(math.tau * s))},
                 "chest": lambda s: {"turn": (2, -8 * math.sin(math.tau * s), 2 * math.sin(math.tau * s))},
                 "head": lambda s: {"turn": (-3, 4 * math.sin(math.tau * s), 0)}}
        for end, shift in (("l", 0), ("r", 0.5)):
            def leg(s, shift=shift):
                p = math.tau * (s + shift)
                return {"turn": (22 * math.sin(p) + 10 * max(0, math.cos(p)), 0, 0)}

            def shin(s, shift=shift):
                return {"turn": (-8 - 34 * max(0, math.cos(math.tau * (s + shift))), 0, 0)}

            def foot(s, shift=shift):
                p = math.tau * (s + shift)
                return {"turn": (4 - 16 * math.sin(p) + 14 * max(0, math.cos(p)), 0, 0)}

            def arm(s, shift=shift):
                return {"turn": (-20 * math.sin(math.tau * (s + shift)), 0, 0)}
            moves.update({f"leg {end}": leg, f"shin {end}": shin, f"foot {end}": foot, f"arm {end}": arm})
        return moves
    m.clip("walk", 1.5, walk(), 33)
    m.clip("idle", 3, {"chest": lambda s: {"turn": (1.5 * math.sin(math.tau * s), 0, 0)}, "head": lambda s: {"turn": (0, 14 * math.sin(math.tau * s), 0)}}, 17)

    def smash(s):
        """Up slowly, down at 0.55, and back."""
        if s < 0.5:
            return 150 * math.sin(s / 0.5 * math.pi / 2)
        if s < 0.58:
            return 150 - 190 * (s - 0.5) / 0.08
        return -40 * (1 - (s - 0.58) / 0.42)

    def bend(s):
        return -10 * min(1, s * 2) if s < 0.5 else (26 * min(1, (s - 0.5) / 0.08) if s < 0.58 else 26 * (1 - (s - 0.58) / 0.42)) - 10 * max(0, 1 - (s - 0.5) / 0.08)
    m.clip("attack", 1.6, {"arm l": lambda s: {"turn": (smash(s), 0, 0)}, "arm r": lambda s: {"turn": (smash(s), 0, 0)},
                           "chest": lambda s: {"turn": (-bend(s), 0, 0)}, "hips": lambda s: {"move": (0, -0.12 * max(0, math.sin(math.pi * s)), 0)}}, 41)
    return m


# Small things


def slag_ball():
    m = Model()
    m.node("slag")
    m.ball((0, 0, 0), 0.24, MELT, 14, 8)
    return m


def scrap():
    """What a machine leaves behind."""
    m = Model()
    m.node("scrap")
    m.gear((0, 0.10, 0), unit((0.2, 1, 0.1)), 0.24, 9, 0.07, BRASS)
    with m.at((0.08, 0.20, 0.06), turn(35, 20, 10)):
        m.gear((0, 0, 0), (0, 0, 1), 0.17, 8, 0.05, STEEL)
    m.cylinder((-0.20, 0.10, 0.10), (0.12, 0.24, -0.16), 0.035, COPPER, 8)
    m.ring((-0.05, 0.05, -0.12), (0, 1, 0.2), 0.13, 0.02, SIGNAL, 14, 6)
    return m


def wreck(kind):
    m = Model()
    m.node("wreck")
    if kind == 0:
        m.gear((0, 0, 0), (0, 1, 0), 0.30, 10, 0.10, IRON)
    elif kind == 1:
        m.box((0, 0, 0), (0.62, 0.10, 0.42), RUST, 0.02)
        m.rivets([(x, 0.05, z) for x in (-0.24, 0.24) for z in (-0.14, 0.14)], (0, 1, 0), 0.03, IRON)
        m.box((0.1, -0.07, 0), (0.3, 0.06, 0.30), DARK, 0.01)
    elif kind == 2:
        m.cylinder((-0.30, 0, 0), (0.30, 0, 0), 0.11, COPPER, 12, bevel=0.02)
        for x in (-0.18, 0.18):
            m.cylinder((x - 0.03, 0, 0), (x + 0.03, 0, 0), 0.14, DARK, 12)
    else:
        m.tube([(-0.34, 0, 0), (0, 0.08, 0), (0.32, 0, 0.05)], [0.06, 0.075, 0.03], IRON, 8)
        m.ball((-0.34, 0, 0), 0.09, BRASS, 8, 6)
    return m


def spin_keys(m, name, axis, sense, keys=49):
    """Adds a whole turn around any axis to the last clip."""
    clip = m.clips[-1]
    u = np.asarray(axis)

    def rows(s):
        a = math.tau * s * sense
        k = np.array([[0, -u[2], u[1]], [u[2], 0, -u[0]], [-u[1], u[0], 0]])
        return np.eye(3) + math.sin(a) * k + (1 - math.cos(a)) * k @ k

    def angles(r):
        return (math.degrees(math.atan2(r[2, 1], r[2, 2])), math.degrees(math.asin(max(-1, min(1, -r[2, 0])))),
                math.degrees(math.atan2(r[1, 0], r[0, 0])))
    clip[2][name] = [{"turn": angles(rows(s))} for s in np.linspace(0, 1, keys)]


MODELS = {
    "ground": ground,
    "furnace": furnace, "column": column, "solid_wall": solid_wall, "soft_wall": soft_wall, "barricade": barricade,
    "gateway": gateway, "yard_wall_a": lambda: yard_wall(0), "yard_wall_b": lambda: yard_wall(1),
    "yard_wall_c": lambda: yard_wall(2), "yard_gate": yard_gate, "crate": crate, "rubble": rubble, "barrel": barrel, "coal_heap": coal_heap,
    "bell": bell, "lamp_post": lamp_post, "crane": crane, "cart": cart, "ingots": ingots, "stack": stack, "hall": hall,
    "tank": tank, "tower": tower, "turret_base": lambda: turret_base(True), "turret_site": lambda: turret_base(False),
    "turret_gun": turret_gun,
    "rivet_gun": rivet_gun, "hod": hod,
    "scrapper": scrapper, "breaker": breaker, "spitter": spitter, "colossus": colossus, "slag_ball": slag_ball, "furnace_solid": furnace_solid,
    "scrap": scrap, "wreck_a": lambda: wreck(0), "wreck_b": lambda: wreck(1), "wreck_c": lambda: wreck(2),
    "wreck_d": lambda: wreck(3),
}


def main():
    target = HERE / "models"
    target.mkdir(exist_ok=True)
    for name in sys.argv[1:] or MODELS:
        model = MODELS[name]()
        for spin in getattr(model, "spins", []):
            spin_keys(model, *spin)
        count = model.save(target / f"{name}.glb")
        print(f"{name}: {count} triangles, {len(model.parts)} parts, "
              f"{(target / f'{name}.glb').stat().st_size // 1024} KiB")


if __name__ == "__main__":
    main()
