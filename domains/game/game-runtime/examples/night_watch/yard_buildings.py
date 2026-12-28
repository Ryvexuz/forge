"""The larger things of the yard: a store and the house of the watch, an open shed, a cart, firewood, a pump with its
trough, and the roofs of the town behind the wall. Used by make_yard.py. All stand on y = 0 and face +Z.
"""

import math
import random

import numpy as np

from building import paint, worn_box
from shapes import Look, Model, turn

# Those with a material of nodes in the level have it by these names. The colour is for the rest of the time.
BRICK = Look("brick", (0.34, 0.20, 0.15), 0.9)
STONE = Look("stone", (0.36, 0.35, 0.33), 0.85)
COPING = Look("coping", (0.36, 0.35, 0.33), 0.85)
PLASTER = Look("plaster", (0.45, 0.41, 0.34), 0.9)
TILE = Look("tile", (0.24, 0.12, 0.09), 0.8)
WOOD = Look("wood", (0.40, 0.27, 0.15), 0.8)
TIMBER = Look("timber", (0.16, 0.11, 0.07), 0.85)
# The same for boards and beams that stand, as their grain goes up.
WOOD_UP = Look("wood_up", (0.40, 0.27, 0.15), 0.8)
TIMBER_UP = Look("timber_up", (0.16, 0.11, 0.07), 0.85)
IRON = Look("iron", (0.16, 0.17, 0.19), 0.5, 1.0)
BARK = Look("bark", (0.16, 0.12, 0.09), 0.9)
CUT = Look("cut", (0.50, 0.36, 0.21), 0.85)
LIT = Look("lit", (1.0, 0.8, 0.5), 0.4, glow=(1.0, 0.58, 0.22), strength=1.2)
FAR_LIT = Look("far_lit", (0.5, 0.4, 0.25), 0.4, glow=(1.0, 0.56, 0.2), strength=0.55)
DARK = Look("dark", (0.015, 0.018, 0.022), 0.12)
WATER = Look("still", (0.012, 0.016, 0.018), 0.03)
# In the mist behind the walls plain colours do, and take a millisecond less on a small GPU.
FAR_PLASTER, FAR_BRICK = Look("far_plaster", (0.30, 0.28, 0.24), 0.9), Look("far_brick", (0.17, 0.10, 0.08), 0.9)
FAR_TILE, FAR_STONE = Look("far_tile", (0.13, 0.075, 0.06), 0.85), Look("far_stone", (0.19, 0.18, 0.17), 0.9)
FAR_COPING, FAR_TIMBER_UP = Look("far_coping", (0.25, 0.24, 0.22), 0.9), Look("far_timber", (0.06, 0.045, 0.03), 0.9)
FAR_IRON = Look("far_iron", (0.03, 0.03, 0.035), 0.6)
SACK = Look("sack", (0.24, 0.18, 0.11), 0.95)


def near(way, reach):
    """1 where something is met, and less further away."""
    return math.exp(-max(way, 0.0) / reach)


def splashed(x, y, z):
    """Dirt from the ground, and what rain washes down from the top of a wall."""
    return max(near(y, 0.35), 0.6 * near(2.8 - y, 0.25))


def damp(x, y, z):
    return 0.9 * near(y, 0.2)


def block(m, middle, size, look, bevel=0.02, faces="xXyYzZ", rim=0.05, dirt=lambda x, y, z: 0.0, cell=0.4):
    """A box with worn edges, and dirt where a function of the place says so."""
    points, normals, edges, squares = worn_box(middle, size, bevel, cell, rim, faces)
    colors = [paint(dirt(*p), e) for p, e in zip(points, edges)]
    m.add(points, normals, [(0, 0)] * len(points), [t for a, b, c, d in squares for t in ((a, b, c), (a, c, d))], look, colors)


def board(m, start, end, wide, thick, look=TIMBER):
    """A beam from one place to another in the plane of x and y, or along z."""
    way = [b - a for a, b in zip(start, end)]
    long = math.hypot(*way)
    middle = [(a + b) / 2 for a, b in zip(start, end)]
    if abs(way[2]) > 1e-6:
        turned = turn(x=-math.degrees(math.atan2(way[1], way[2])))
        size = (wide, thick, long)
    else:
        turned = turn(z=math.degrees(math.atan2(way[1], way[0])))
        size = (long, wide, thick)
    with m.at(middle, turned):
        block(m, (0, 0, 0), size, look, 0.012, rim=0.025, cell=0.8)


def slope(m, wide, low, high, out=0.35, thick=0.09):
    """One side of a roof from a low edge (y, z) to a high one, with the ends of its rafters below."""
    (y0, z0), (y1, z1) = low, high
    long = math.hypot(y1 - y0, z1 - z0)
    way = (y1 - y0) / long, (z1 - z0) / long
    y0, z0 = y0 - way[0] * out, z0 - way[1] * out
    angle = -math.degrees(math.atan2(y1 - y0, z1 - z0))
    with m.at((0, (y0 + y1) / 2, (z0 + z1) / 2), turn(x=angle)):
        lift = 1 if math.cos(math.radians(angle)) > 0 else -1
        block(m, (0, lift * thick / 2, 0), (wide, thick, long + out), TILE, 0.025, rim=0.04, cell=1.2)
        count = max(2, round(wide / 0.8))
        for n in range(count):
            block(m, ((n + 0.5) * wide / count - wide / 2, -lift * 0.06, 0), (0.09, 0.12, long + out - 0.1), TIMBER, 0.01, "xXyYzZ", 0, cell=3)


def gable(m, x, wide, low, high, thick, look):
    """The three corners of a wall below a roof."""
    half = wide / 2
    m.prism([(-half, low), (half, low), (0, high)], (x, 0, 0), (0, 0, 1), (0, 1, 0), thick, look)


def ridge(m, wide, y):
    for n in range(round(wide / 0.42)):
        x = (n + 0.5) * wide / round(wide / 0.42) - wide / 2
        m.cylinder((x - 0.225, y, 0), (x + 0.215, y + 0.004, 0), 0.105, TILE, 10, 0.095)


def window(m, x, y, z, wide, high, pane, panes=(2, 3), shutters=False):
    """With a sill and a lintel of stone and bars of wood, in a wall that faces +Z at `z`."""
    block(m, (x, y - high / 2 - 0.07, z + 0.05), (wide + 0.34, 0.14, 0.26), COPING, 0.02, "xXyYZ", dirt=lambda *p: 0.4)
    block(m, (x, y + high / 2 + 0.11, z + 0.02), (wide + 0.4, 0.22, 0.12), STONE, 0.02, "xXyYZ")
    m.box((x, y, z + 0.005), (wide, high, 0.01), pane, 0, "Z")
    for side in (-1, 1):
        block(m, (x + side * (wide / 2 + 0.02), y, z + 0.04), (0.08, high, 0.08), WOOD_UP, 0.008, "xXyYZ", 0.015)
        block(m, (x, y + side * (high / 2 - 0.03), z + 0.04), (wide, 0.07, 0.078), WOOD, 0.008, "yYZ", 0.015)
        if shutters:
            block(m, (x + side * (wide * 0.75 + 0.09), y, z + 0.035), (wide / 2, high, 0.05), WOOD_UP, 0.01, "xXyYZ", 0.02)
            for up in (-0.32, 0.32):
                m.box((x + side * (wide * 0.75 + 0.07), y + up * high, z + 0.066), (wide / 2, 0.045, 0.012), IRON, 0.003, "xXyYZ")
    for n in range(1, panes[0]):
        m.box((x - wide / 2 + wide * n / panes[0], y, z + 0.03), (0.032, high, 0.04), WOOD, 0.004, "xXZ")
    for n in range(1, panes[1]):
        m.box((x, y - high / 2 + high * n / panes[1], z + 0.03), (wide, 0.028, 0.038), WOOD, 0.004, "yYZ")


def door(m, x, z, wide, high, leaves=1):
    """Boards that stand, straps of iron, and a frame of beams around it."""
    each = wide / leaves
    for leaf in range(leaves):
        left = x - wide / 2 + leaf * each
        count = round(each / 0.17)
        for n in range(count):
            at = left + (n + 0.5) * each / count
            out = 0.005 * (n * 7 % 3)
            block(m, (at, high / 2 + 0.03, z + 0.03 + out), (each / count - 0.006, high - 0.05, 0.05), WOOD_UP, 0.008, "xXyYZ", 0.02, damp, 0.8)
        for up in (0.2, 0.8):
            m.box((left + each / 2, high * up, z + 0.068), (each * 0.92, 0.07, 0.014), IRON, 0.004, "xXyYZ")
    m.ring((x + (0.06 if leaves > 1 else wide * 0.36), high * 0.48, z + 0.085), (0, 0, 1), 0.055, 0.009, IRON, 12, 5)
    for side in (-1, 1):
        block(m, (x + side * (wide / 2 + 0.08), high / 2, z + 0.05), (0.16, high, 0.14), TIMBER_UP, 0.015, "xXyYZ", dirt=damp)
    block(m, (x, high + 0.1, z + 0.05), (wide + 0.5, 0.2, 0.16), TIMBER, 0.02, "xXyYZ")


def gutter(m, wide, y, z, down):
    """Along the lower edge of a roof, with a pipe to the ground at `down`, which leans to the wall at `z - 0.4`."""
    m.lathe([(0.075, 0), (0.075, wide), (0.062, wide), (0.062, 0)], IRON, 8, (-wide / 2, y, z), (1, 0, 0), smooth=80)
    line = [(down, y, z), (down, y - 0.22, z), (down, y - 0.5, z - 0.3), (down, 0.3, z - 0.3), (down + 0.02, 0.12, z - 0.12)]
    m.pipe(line, 0.045, IRON, 0.08, 8)
    for up in (0.9, y * 0.62):
        m.cylinder((down, up, z - 0.3), (down, up + 0.05, z - 0.3), 0.058, IRON, 8)
        m.box((down, up + 0.025, z - 0.36), (0.03, 0.03, 0.12), IRON, 0.004)


def chimney(m, x, z, foot, top):
    block(m, (x, (foot + top) / 2, z), (0.62, top - foot, 0.5), BRICK, 0.012, "xXzZ", dirt=lambda x, y, z: 0.7 * near(top - y, 0.3))
    block(m, (x, top + 0.04, z), (0.76, 0.12, 0.64), COPING, 0.02, dirt=lambda *p: 0.6)
    for side in (-0.15, 0.15):
        m.cylinder((x + side, top + 0.1, z), (x + side, top + 0.42, z), 0.1, TILE, 12, 0.085)


def corners(m, wide, deep, high, stones=0.36):
    """Large stones up the four corners of a house, long and short in turns."""
    count = round(high / stones)
    for n in range(count):
        y = (n + 0.5) * high / count
        a, b = (0.52, 0.34) if n % 2 else (0.34, 0.52)
        for sx in (-1, 1):
            for sz in (-1, 1):
                block(m, (sx * (wide / 2 + 0.03 - a / 2), y, sz * (deep / 2 + 0.03 - b / 2)), (a, high / count - 0.012, b), STONE, 0.02,
                      ("X" if sx > 0 else "x") + ("Z" if sz > 0 else "z") + "yY", 0.03, splashed, 0.6)


def store():
    """Bricks between corners of stone, two wide doors and a hatch under the roof."""
    m = Model()
    m.node("store")
    wide, deep, high, top = 9.0, 5.0, 3.3, 5.5
    block(m, (0, high / 2, 0), (wide, high, deep), BRICK, 0.01, "xXzZ", 0, splashed)
    block(m, (0, 0.2, 0), (wide + 0.1, 0.4, deep + 0.1), STONE, 0.03, "xXYzZ", dirt=splashed)
    corners(m, wide, deep, high)
    for side in (-1, 1):
        gable(m, side * (wide / 2 - 0.1), deep, high, top, 0.2, BRICK)
        slope(m, wide + 0.7, (high, side * deep / 2), (top, 0))
    ridge(m, wide + 0.7, top + 0.1)
    face = deep / 2
    door(m, -1.2, face, 2.6, 2.5, 2)
    window(m, 1.6, 1.75, face, 0.9, 1.1, LIT)
    window(m, 3.2, 1.75, face, 0.9, 1.1, DARK)
    window(m, -3.45, 1.75, face, 0.7, 1.1, DARK)
    block(m, (0.4, 0.06, face + 0.5), (6.2, 0.12, 1.0), COPING, 0.03, "xXYZ", dirt=lambda x, y, z: 0.5)
    gutter(m, wide + 0.6, high - 0.22, face + 0.42, wide / 2 - 0.35)
    chimney(m, 2.9, -0.6, high + 0.9, top + 0.75)
    # The arm of a lamp above the doors. The light is in the level.
    m.tube([(-1.2, 2.95, face), (-1.2, 3.02, face + 0.3), (-1.2, 2.98, face + 0.42)], 0.018, IRON, 6)
    m.lathe([(0.03, 0.1), (0.05, 0.07), (0.17, 0), (0.165, -0.008)], IRON, 14, (-1.2, 2.86, face + 0.42))
    m.ball((-1.2, 2.84, face + 0.42), 0.05, LIT, 10, 6)
    return m


def house():
    """Where the watch sits: plaster between beams on a foot of stone, with light in the windows."""
    m = Model()
    m.node("house")
    wide, deep, foot, high, top = 4.2, 3.4, 0.7, 2.9, 4.9
    block(m, (0, foot / 2, 0), (wide + 0.12, foot, deep + 0.12), STONE, 0.03, "xXYzZ", dirt=splashed)
    block(m, (0, (foot + high) / 2, 0), (wide, high - foot, deep), PLASTER, 0.01, "xXzZ", 0,
          lambda x, y, z: max(0.8 * near(y - foot, 0.3), 0.5 * near(high - y, 0.2)), 0.5)
    for side in (-1, 1):
        gable(m, side * (wide / 2 - 0.1), deep, high, top, 0.2, PLASTER)
        slope(m, wide + 0.6, (high, side * deep / 2), (top, 0), 0.4)
        # Beams stand out of the plaster by three centimetres.
        for x in (-wide / 2 + 0.08, -0.62, 0.52, wide / 2 - 0.08):
            block(m, (x, (foot + high) / 2, side * (deep / 2 - 0.04)), (0.16, high - foot, 0.14), TIMBER_UP, 0.015, "xXzZ", 0.02, damp)
        for y in (foot + 0.08, high - 0.08):
            block(m, (0, y, side * (deep / 2 - 0.035)), (wide + 0.06, 0.16, 0.14), TIMBER, 0.015, "xXyYzZ", 0.02)
            block(m, (side * (wide / 2 - 0.035), y, 0), (0.14, 0.16, deep + 0.06), TIMBER, 0.015, "xXyYzZ", 0.02)
        out = side * (wide / 2 + 0.015)
        block(m, (out, (high + top) / 2 - 0.15, 0), (0.05, top - high - 0.3, 0.15), TIMBER_UP, 0.01, "xXzZ", 0.02)
        with m.at((out, 1.8, side * 0.0), turn(x=38)):
            block(m, (0, 0, 0), (0.05, 2.5, 0.14), TIMBER_UP, 0.01, "xXzZ", 0.02)
    ridge(m, wide + 0.6, top + 0.1)
    face = deep / 2 + 0.03
    door(m, -1.25, face, 0.95, 2.05)
    window(m, 1.22, 1.8, face, 0.95, 0.95, LIT)
    block(m, (-1.25, 0.09, face + 0.3), (1.3, 0.18, 0.6), COPING, 0.03, "xXYZ", dirt=lambda *p: 0.4)
    # The side toward the way has a window as well.
    with m.at((0, 0, 0), turn(y=90)):
        window(m, 0.2, 1.8, wide / 2 + 0.03, 0.7, 0.9, LIT)
    gutter(m, wide + 0.5, high - 0.24, face + 0.4, wide / 2 - 0.2)
    chimney(m, 1.2, -0.7, high + 0.7, top + 0.7)
    return m


def shed():
    """A roof on posts that leans to a wall behind it."""
    m = Model()
    m.node("shed")
    wide, deep, low, high = 7.0, 3.2, 2.35, 3.35
    for n in range(4):
        x = -wide / 2 + 0.15 + n * (wide - 0.3) / 3
        block(m, (x, 0.12, deep / 2), (0.34, 0.24, 0.34), COPING, 0.03, "xXYzZ", dirt=splashed)
        block(m, (x, low / 2 + 0.05, deep / 2), (0.17, low - 0.2, 0.17), TIMBER_UP, 0.02, "xXzZ", dirt=damp)
        block(m, (x, high / 2, -deep / 2 + 0.1), (0.17, high, 0.17), TIMBER_UP, 0.02, "xXzZ", dirt=damp)
        board(m, (x, low - 0.02, deep / 2), (x, high - 0.1, -deep / 2 + 0.1), 0.12, 0.16)
        for side in (-1, 1):
            if abs(x + side * 0.6) < wide / 2:
                board(m, (x + side * 0.03, low - 0.75, deep / 2), (x + side * 0.62, low - 0.12, deep / 2), 0.1, 0.1)
    board(m, (-wide / 2 - 0.1, low - 0.04, deep / 2), (wide / 2 + 0.1, low - 0.04, deep / 2), 0.17, 0.17)
    board(m, (-wide / 2 - 0.1, high - 0.08, -deep / 2 + 0.1), (wide / 2 + 0.1, high - 0.08, -deep / 2 + 0.1), 0.17, 0.17)
    slope(m, wide + 0.5, (low + 0.12, deep / 2), (high + 0.1, -deep / 2), 0.3)
    # A lantern hangs from the beam in front. Its light is in the level.
    m.cylinder((0.05, low - 0.12, deep / 2 - 0.12), (0.05, low - 0.34, deep / 2 - 0.12), 0.006, IRON, 5)
    m.lathe([(0.075, -0.6), (0.08, -0.57), (0.055, -0.55), (0.05, -0.4), (0.075, -0.385), (0.02, -0.33), (0, -0.33)], IRON, 12, (0.05, low, deep / 2 - 0.12))
    m.cylinder((0.05, low - 0.545, deep / 2 - 0.12), (0.05, low - 0.41, deep / 2 - 0.12), 0.058, LIT, 12)
    # Boards close it on the left.
    for n in range(16):
        z = -deep / 2 + 0.1 + (n + 0.5) * (deep - 0.2) / 16
        tall = high - 0.15 + (low - high) * (n + 0.5) / 16 - 0.03 * (n * 5 % 3)
        block(m, (-wide / 2 + 0.04, tall / 2 + 0.04, z), (0.03, tall, (deep - 0.2) / 16 - 0.012), WOOD_UP, 0.006, "xXyYzZ", 0.02, damp, 0.9)
    return m


def log(m, at, long, radius, rng, axis=2):
    """Bark around it and the cut at both ends."""
    a, b = list(at), list(at)
    a[axis] -= long / 2
    b[axis] += long / 2
    m.cylinder(a, b, radius, BARK, 9, radius * rng.uniform(0.85, 1), caps=(False, False))
    for end, sign in ((a, -1), (b, 1)):
        over = list(end)
        over[axis] += sign * 0.002
        m.cylinder(end, over, radius * 0.97, CUT, 9, radius * 0.97, caps=(sign < 0, sign > 0))


def stacked(m, wide, high, long, rng, at=(0, 0, 0)):
    """Firewood between two posts."""
    y, row = 0.0, 0
    while y < high:
        x, radius = -wide / 2, 0.075
        while x < wide / 2 - 0.05:
            r = rng.uniform(0.05, 0.085)
            log(m, (at[0] + x + r, at[1] + y + r + 0.004 * row, at[2] + rng.uniform(-0.04, 0.04)), long * rng.uniform(0.94, 1.03), r, rng)
            x += 2 * r + 0.004
        y += 1.72 * radius
        row += 1


def firewood():
    m = Model()
    m.node("firewood")
    rng = random.Random(4)
    stacked(m, 1.9, 1.15, 0.45, rng)
    for side in (-1, 1):
        block(m, (side * 1.0, 0.68, 0), (0.09, 1.36, 0.09), TIMBER_UP, 0.012, dirt=damp)
    # A few have come down.
    for x, z, turned in ((-0.5, 0.52, 70), (0.35, 0.62, 15), (0.62, 0.44, 100), (1.35, 0.3, 40)):
        with m.at((x, 0.07, z), turn(y=turned)):
            log(m, (0, 0, 0), 0.45, 0.07, rng)
    return m


def rounded(points, tris, wide):
    """Normals of a tube of rings that are `wide` points long, the last of which is the first again."""
    points, tris = np.array(points), np.array(tris)
    a, b, c = (points[tris[:, k]] for k in range(3))
    normals = np.zeros_like(points)
    for k in range(3):
        np.add.at(normals, tris[:, k], np.cross(c - a, b - a))
    rings = normals.reshape(-1, wide, 3)
    rings[:, 0] += rings[:, -1]
    rings[:, -1] = rings[:, 0]
    out = points.reshape(-1, wide, 3) - points.reshape(-1, wide, 3)[:, :-1].mean(1, keepdims=True)
    rings *= np.where((rings * out).sum() < 0, -1, 1)
    return (rings / np.maximum(np.linalg.norm(rings, axis=2, keepdims=True), 1e-9)).reshape(-1, 3)


def sack(m, at, size, seed):
    """Full of grain, on its side."""
    rng = random.Random(seed)
    phases = [rng.uniform(0, math.tau) for _ in range(5)]
    points, uv, tris = [], [], []
    rows, sides = 20, 28
    for r in range(rows + 1):
        # From one seam to the other. It is wide up to them and gets thin there.
        along = -math.cos(math.pi * r / rows)
        tall = max(1 - abs(along) ** 4.5, 0.0) ** 0.62 + 0.03
        broad = 0.86 + 0.14 * (1 - along * along)
        for s in range(sides + 1):
            a = math.tau * s / sides
            c, d = math.cos(a), math.sin(a)
            c, d = (math.copysign(abs(v) ** 0.72, v) for v in (c, d))
            fold = 0.05 * math.sin(4 * a + 3 * along + phases[0]) + 0.03 * math.sin(9 * a + phases[1]) * abs(along) + 0.05 * math.sin(3.1 * along + phases[2])
            sag = 0.10 * math.cos(2.2 * along + phases[3])
            up = 0.5 + d * tall * (0.5 + 0.5 * fold) if d > 0 else 0.5 + d * tall * 0.5
            points.append((at[0] + along * size[0] / 2 * (1 + 0.03 * math.sin(2 * a + phases[4])), at[1] + size[1] * (up - sag * tall * (d > 0) * d),
                           at[2] + c * broad * (1 + fold) * size[2] / 2))
            uv.append((r / rows * 4, s / sides * 4))
    for r in range(rows):
        for s in range(sides):
            a, b = r * (sides + 1) + s, (r + 1) * (sides + 1) + s
            tris += [(a, a + 1, b + 1), (a, b + 1, b)]
    m.add(points, rounded(points, tris, sides + 1), uv, tris, SACK)


def wheel(m, at, radius, spokes=12):
    """Upright and across x: a hub, spokes, a rim of wood and a tyre of iron."""
    x, y, z = at
    m.lathe([(0, -0.16), (0.07, -0.16), (0.1, -0.05), (0.1, 0.05), (0.07, 0.16), (0, 0.16)], TIMBER, 14, at, (1, 0, 0), smooth=50)
    for side in (-0.11, 0.11):
        m.cylinder((x + side - 0.015, y, z), (x + side + 0.015, y, z), 0.09, IRON, 14)
    for n in range(spokes):
        a = math.tau * n / spokes
        out = (0, math.cos(a), math.sin(a))
        m.cylinder([c + 0.08 * o for c, o in zip(at, out)], [c + (radius - 0.07) * o for c, o in zip(at, out)], 0.024, TIMBER, 6, 0.018, caps=(False, False))
    r0, r1 = radius - 0.095, radius - 0.012
    m.lathe([(r0, -0.035), (r1, -0.035), (r1, 0.035), (r0, 0.035), (r0, -0.035)], TIMBER, 36, at, (1, 0, 0), smooth=30)
    m.lathe([(r1 - 0.002, -0.036), (radius, -0.036), (radius, 0.036), (r1 - 0.002, 0.036)], IRON, 36, at, (1, 0, 0), smooth=30)


def cart():
    """With two wheels and its shafts on the ground, half loaded."""
    m = Model()
    m.node("cart")
    radius, along = 0.62, 9.5
    for side in (-1, 1):
        wheel(m, (side * 0.86, radius, 0), radius)
    m.cylinder((-0.95, radius, 0), (0.95, radius, 0), 0.04, IRON, 10)
    with m.at((0, radius + 0.06, 0), turn(x=along)):
        for side in (-1, 1):
            block(m, (side * 0.5, 0.04, 0.55), (0.09, 0.11, 3.7), TIMBER, 0.02, rim=0.03, cell=0.9)
            # Sides of three boards, with uprights.
            for n in range(3):
                block(m, (side * 0.68, 0.24 + 0.15 * n, -0.15), (0.03, 0.142, 2.1), WOOD, 0.008, rim=0.025, cell=0.7)
            for z in (-1.1, -0.15, 0.8):
                block(m, (side * 0.71, 0.32, z), (0.05, 0.56, 0.07), TIMBER, 0.008, rim=0.02)
        for n in range(12):
            block(m, (0, 0.12, -1.13 + n * 0.176), (1.36, 0.032, 0.168), WOOD, 0.008, rim=0.02, cell=0.7)
        for n in range(3):
            block(m, (0, 0.24 + 0.15 * n, 0.93), (1.36, 0.142, 0.03), WOOD, 0.008, rim=0.025, cell=0.7)
        sack(m, (0.0, 0.14, 0.55), (0.95, 0.34, 0.5), 1)
        sack(m, (-0.02, 0.14, 0.02), (0.98, 0.36, 0.52), 2)
        sack(m, (0.05, 0.42, 0.3), (0.9, 0.32, 0.5), 3)
    return m


def sacks():
    m = Model()
    m.node("sacks")
    for n, (x, y, z, turned) in enumerate(((0, 0, 0, 8), (0.05, 0, 0.55, -6), (0, 0.29, 0.26, 14), (0.95, 0, 0.3, 70))):
        with m.at((x, y, z), turn(y=turned)):
            sack(m, (0, 0, 0), (0.92, 0.33, 0.52), n + 5)
    return m


def pump():
    """A pump of iron over a trough of stone."""
    m = Model()
    m.node("pump")
    for x, z, a, b in ((0, 0.27, 1.7, 0.12), (0, -0.27, 1.7, 0.12), (-0.79, 0, 0.12, 0.44), (0.79, 0, 0.12, 0.44)):
        block(m, (x, 0.28, z), (a, 0.56, b), COPING, 0.025, dirt=lambda x, y, z: max(near(y, 0.2), 0.5), cell=0.3)
    m.box((0, 0.44, 0), (1.5, 0.01, 0.44), WATER, 0, "Y")
    x, z = 0.0, -0.62
    block(m, (x, 0.06, z), (0.6, 0.12, 0.5), COPING, 0.02, "xXYzZ", dirt=splashed)
    m.lathe([(0.13, 0.12), (0.13, 0.16), (0.075, 0.2), (0.07, 0.75), (0.1, 0.78), (0.1, 0.82), (0.085, 0.84), (0.085, 1.16), (0.11, 1.19), (0.1, 1.25), (0.03, 1.33), (0, 1.33)],
            IRON, 18, (x, 0, z), smooth=35)
    m.tube([(x, 1.0, z + 0.07), (x, 1.02, z + 0.25), (x, 0.98, z + 0.36), (x, 0.88, z + 0.4)], [0.045, 0.036, 0.034, 0.038], IRON, 10)
    m.tube([(x, 1.33, z), (x, 1.47, z)], 0.014, IRON, 6)
    m.tube([(x, 1.44, z + 0.08), (x, 1.47, z), (x, 1.42, z - 0.25), (x, 1.2, z - 0.5), (x, 0.92, z - 0.58)], [0.014, 0.018, 0.016, 0.015, 0.02], IRON, 8)
    return m


def town():
    """Roofs behind the wall, with a light here and there. Nobody comes close."""
    m = Model()
    m.node("town")
    rng = random.Random(11)
    x = -44.0
    while x < 44:
        wide, deep, high = rng.uniform(6, 10), rng.uniform(6, 8), rng.uniform(4.0, 7.5)
        middle, back = x + wide / 2, rng.uniform(-3, 2)
        x += wide + rng.choice((0.0, 0.0, 0.6, 3.0))
        if abs(middle - 13) < 5:
            continue
        look = rng.choice((FAR_PLASTER, FAR_BRICK, FAR_PLASTER))
        along = rng.random() < 0.6
        tall = high + (deep if along else wide) * rng.uniform(0.42, 0.55)
        with m.at((middle, 0, back)):
            m.box((0, high / 2, 0), (wide, high, deep), look, 0, "xXzZ")
            across, long, spin = (deep, wide, 0) if along else (wide, deep, 90)
            with m.at((0, 0, 0), turn(y=spin)):
                for side in (-1, 1):
                    gable(m, side * (long / 2 - 0.05), across, high, tall, 0.1, look)
                    slope_far(m, long + 0.5, (high, side * across / 2), (tall, 0))
                for _ in range(rng.choice((1, 1, 2))):
                    at = rng.uniform(-0.35, 0.35) * long
                    m.box((at, tall - 0.1, rng.uniform(-0.6, 0.6)), (0.7, 2.0, 0.55), FAR_BRICK, 0, "xXYzZ")
            rows = 2 if high > 5.4 else 1
            for row in range(rows):
                for n in range(int(wide // 1.9)):
                    at = (n + 0.5) * wide / (wide // 1.9) - wide / 2
                    y, z, lit = high - 1.4 - 2.4 * row, deep / 2, rng.random() < 0.16
                    m.box((at, y, z + 0.03), (0.85, 1.2, 0.04), FAR_LIT if lit else DARK, 0, "Z")
                    m.box((at, y - 0.68, z + 0.06), (1.1, 0.14, 0.12), FAR_COPING, 0, "XxYZ")
                    m.box((at, y, z + 0.07), (0.09, 1.2, 0.04), FAR_TIMBER_UP, 0, "Z")
                    m.box((at, y + 0.2, z + 0.07), (0.85, 0.08, 0.04), FAR_TIMBER_UP, 0, "Z")
    # The tower of a church, where the row is open.
    m.box((13, 6.5, -2), (4.2, 13, 4.2), FAR_STONE, 0.02, "xXzZ")
    m.box((13, 13.1, -2), (4.7, 0.35, 4.7), FAR_COPING, 0.02)
    m.cylinder((13, 13.2, -2), (13, 22, -2), 2.75, FAR_TILE, 8, 0.05)
    m.box((13, 10.8, 0.12), (0.9, 1.9, 0.05), DARK, 0, "Z")
    m.lathe([(0, 0.04), (0.8, 0.04)], FAR_LIT, 24, (13, 8.2, 0.12), (0, 0, 1))
    m.ring((13, 8.2, 0.16), (0, 0, 1), 0.82, 0.07, FAR_IRON, 24, 6)
    for a, long in ((20, 0.62), (-95, 0.42)):
        with m.at((13, 8.2, 0.18), turn(z=a)):
            m.box((0, long / 2, 0), (0.07, long, 0.01), FAR_IRON, 0, "Z")
    m.cylinder((13, 21.8, -2), (13, 23.2, -2), 0.05, FAR_IRON, 6)
    m.box((13, 22.8, -2), (0.7, 0.08, 0.08), FAR_IRON, 0.01)
    return m


def slope_far(m, wide, low, high):
    (y0, z0), (y1, z1) = low, high
    long = math.hypot(y1 - y0, z1 - z0) + 0.5
    angle = -math.degrees(math.atan2(y1 - y0, z1 - z0))
    lift = 1 if math.cos(math.radians(angle)) > 0 else -1
    with m.at((0, (y0 + y1) / 2, (z0 + z1) / 2), turn(x=angle)):
        m.box((0, lift * 0.1, 0), (wide, 0.2, long), FAR_TILE, 0.02)


ALL = (store, house, shed, firewood, cart, sacks, pump, town)
