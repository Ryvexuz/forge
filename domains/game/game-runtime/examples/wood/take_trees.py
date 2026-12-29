#!/usr/bin/env python3
"""Makes the scanned trees in `models/` from the downloads that ASSETS.md lists. Give it the folder that has them, one
folder with a .gltf for each and the picture of its holes beside it, and the names of trees if not all are wanted.
Needs numpy and Pillow, and 3 GB of memory for the largest.

A scan has every needle as triangles, millions of them, but only a few twigs that it repeats. This finds the twigs and
where each copy stands, draws each twig from the front and each of its shoots from the side, and puts such pictures
where the copies were: one that is bent as the twig is, and two that stand on it, along each shoot and across. Trunk and branches
stay what they are. Three simpler versions of each tree, for the distance, come along in the same file.
"""

import io
import json
import sys
from pathlib import Path

import numpy as np
from PIL import Image

from take_models import File, Scan

HERE = Path(__file__).parent

# Scan, its mesh, which of its materials is made of twigs, size, how much light goes through leaves, and how the tree
# grew otherwise: whether it is seen in a mirror, how much taller and wider it is, how far its top is turned against its
# foot in radians, how many metres it leans to the side in the middle, and how much of the bends of its trunk it lost.
AS_IT_IS = (1, 1, 1, 0, 0, 0)
TREES = {
    "fir_a": ("fir_tree_01", 0, "twig", 1.0, 0.3, AS_IT_IS),
    "fir_b": ("fir_tree_01", 1, "twig", 1.0, 0.3, AS_IT_IS),
    "fir_c": ("fir_tree_01", 2, "twig", 1.0, 0.3, AS_IT_IS),
    "fir_small_a": ("fir_sapling_medium", 0, "twigs", 1.0, 0.3, AS_IT_IS),
    "fir_small_b": ("fir_sapling_medium", 1, "twigs", 1.0, 0.3, AS_IT_IS),
    "pine_a": ("pine_tree_01", 0, "twig", 1.0, 0.3, AS_IT_IS),
    "pine_c": ("pine_tree_01", 2, "twig", 1.0, 0.3, AS_IT_IS),
    "ash_a": ("tree_small_02", 0, "leaves", 2.2, 0.6, (1, 1.1, 1, 0, 0, 0.6)),
    "ash_b": ("tree_small_02", 0, "leaves", 2.4, 0.6, (-1, 1.25, 0.95, 1.4, 0.25, 0.9)),
    "ash_c": ("tree_small_02", 0, "leaves", 2.0, 0.6, (1, 1.05, 1.15, -1.8, -0.4, 0.8)),
}
# Needles and leaves throw light at each other until most of it is out again, which no renderer of a game follows. So
# they are brighter here than in the scans by so much.
BRIGHTER = {"fir_tree_01": (1.35, 1.5, 1.3), "fir_sapling_medium": (1.35, 1.5, 1.3), "pine_tree_01": (1.3, 1.75, 1.3),
            "tree_small_02": (2.3, 2.6, 1.25)}
# Flat pictures of thin needles hide less behind them than the needles do. So needles are wider by so many metres on
# either side, and the twigs of the simpler version, which has fewer pictures, are larger by the second number. Measured
# beside the scans: then both cover as much of what is behind.
WIDER = {"fir_tree_01": (0.0028, 1.07), "fir_sapling_medium": (0.0028, 1.07), "pine_tree_01": (0.0, 1.04), "tree_small_02": (0.0, 1.0)}
# Pixels along the picture of all twigs of a scan, and each of its pixels is drawn as so many by so many.
ATLAS = {"leaves": 1024}
LARGE = 2048
FINE = 3
# How far the branches of each version may be from where they are in the scan, in metres.
STRAYS = (0.003, 0.01, 0.03, 0.07)
# In the simpler ones a pixel is wider than many branches. Of those that are thinner than the first number, in metres,
# one in so many stays, and is as much thicker.
THIN = ((0, 1), (0.012, 2), (0.025, 2), (0.05, 3))
# The part of its twigs that a tree has there, and how much larger they are.
FAR = {"fir_tree_01": (0.4, 1.5), "fir_sapling_medium": (0.4, 1.5), "pine_tree_01": (0.4, 1.5), "tree_small_02": (0.4, 1.5)}
UP = np.array([0.0, 1.0, 0.0])


def unit(v):
    return v / np.maximum(np.linalg.norm(v, axis=-1, keepdims=True), 1e-12)


# ---- Finding what repeats -----------------------------------------------------------------------


def fit(shape, others):
    """Size, turn and place that bring some points onto each of the others."""
    a, b = shape.mean(0), others.mean(1)
    x, y = shape - a, others - b[:, None]
    u, s, v = np.linalg.svd(np.einsum("ni,knj->kij", x, y))
    d = np.ones((len(others), 3))
    d[:, 2] = np.sign(np.linalg.det(u @ v))
    turn = (u * d[:, None]) @ v
    size = (s * d).sum(1) / (x**2).sum()
    return size, turn, b - size[:, None] * np.einsum("i,kij->kj", a, turn)


def put(points, places):
    size, turn, at = places
    return size[:, None, None] * np.einsum("ni,kij->knj", points, turn) + at[:, None]


def loose(index, count):
    """Where each piece that hangs together begins, in vertices, and their number at the end."""
    open_ = np.zeros(count + 1, int)
    np.add.at(open_, index.min(1), 1)
    np.add.at(open_, index.max(1), -1)
    return np.concatenate([[0], np.nonzero(np.cumsum(open_)[:count] == 0)[0] + 1])


def repeats(at, uv, index):
    """All twigs: where their vertices and pieces begin and end, and the places of their copies. Copies follow in the
    file piece by piece, so a twig grows from one piece on for as long as the place of that explains the next."""
    ends = loose(index, len(at))
    long = np.diff(ends)
    names = [hash((int(b - a), uv[a:b].round(4).tobytes())) for a, b in zip(ends[:-1], ends[1:])]
    kinds = np.unique(names, return_inverse=True)[1]
    middles = np.add.reduceat(at.astype(float), ends[:-1], axis=0) / long[:, None]
    of_kind = [np.nonzero(kinds == k)[0] for k in range(kinds.max() + 1)]
    free = np.ones(len(long), bool)
    out = []
    for i in range(len(long)):
        if not free[i]:
            continue
        where = of_kind[kinds[i]]
        where = where[free[where]]
        shape = at[ends[i]:ends[i + 1]].astype(float)
        others = np.stack([at[ends[k]:ends[k + 1]] for k in where]).astype(float)
        places = fit(shape, others)
        wide = np.ptp(shape, 0).max()
        good = np.abs(put(shape, places) - others).max((1, 2)) < 0.01 * wide * places[0] + 1e-4
        where, places = where[good], tuple(p[good] for p in places)
        same, size = np.arange(len(where)), 1
        while i + size < len(long) and free[i + size]:
            next_ = where[same] + size
            fits = next_ < len(long)
            fits[fits] &= (kinds[next_[fits]] == kinds[i + size]) & free[next_[fits]]
            some = same[fits]
            meant = places[0][some, None] * np.einsum("i,kij->kj", middles[i + size], places[1][some]) + places[2][some]
            off = np.linalg.norm(meant - middles[where[some] + size], axis=1)
            may = 0.02 * wide + 0.04 * np.linalg.norm(middles[i + size] - shape.mean(0))
            some = some[off < may * places[0][some] + 2e-4]
            if len(some) < max(2, 0.5 * len(same)):
                break
            same, size = some, size + 1
        a, b = ends[i], ends[i + size]
        pick = np.linspace(0, b - a - 1, min(400, b - a)).astype(int)
        others = np.stack([at[ends[k]:ends[k] + b - a][pick] for k in where[same]]).astype(float)
        places = fit(at[a:b][pick].astype(float), others)
        assert np.abs(put(at[a:b][pick].astype(float), places) - others).max() < 0.005, "a copy that is none"
        for k in where[same]:
            free[k:k + size] = False
        name = hash(tuple(names[i:i + size]))
        out.append(dict(name=name, vertices=(a, b), ends=ends[i:i + size + 1] - a, places=places))
    return out


# ---- Drawing twigs ------------------------------------------------------------------------------


class Leaf:
    """The colours of the twigs of a scan, with their holes."""

    def __init__(self, folder, scan, material):
        info = scan.file["materials"][material]["pbrMetallicRoughness"]["baseColorTexture"]
        image = scan.file["images"][scan.file["textures"][info["index"]]["source"]]
        color = Image.open(folder / image["uri"]).convert("RGB")
        [holes] = folder.glob("*lpha.png")
        self.color = (np.asarray(color, np.float32) / 255) ** 2.2
        self.holes = np.asarray(Image.open(holes).convert("L").resize(color.size), np.float32) / 255

    def at(self, uv):
        tall, wide = self.holes.shape
        x, y = ((uv[:, k] % 1 * n).astype(int) % n for k, n in ((0, wide), (1, tall)))
        return self.color[y, x], self.holes[y, x]


def draw(at, normal, uv, light, leaf, low, size, per_metre, wider):
    """Triangles as somebody sees them who looks along -z: colours with coverage, directions and depth. `at` is in the
    space of the picture, `low` its lower left corner, `size` how many pixels it has across and down."""
    wide, tall = (n * FINE for n in size)
    scale = per_metre * FINE
    color, facing = np.zeros((tall, wide, 3), np.float32), np.zeros((tall, wide, 3), np.float32)
    deep = np.full((tall, wide), -np.inf, np.float32)
    x, y = (at[..., 0] - low[0]) * scale, tall - (at[..., 1] - low[1]) * scale
    areas = (x[:, 1] - x[:, 0]) * (y[:, 2] - y[:, 0]) - (y[:, 1] - y[:, 0]) * (x[:, 2] - x[:, 0])
    x0, x1 = np.floor(x.min(1)).astype(int).clip(0), np.ceil(x.max(1)).astype(int).clip(None, wide)
    y0, y1 = np.floor(y.min(1)).astype(int).clip(0), np.ceil(y.max(1)).astype(int).clip(None, tall)
    for i in np.nonzero((np.abs(areas) > 1e-6) & (x1 > x0) & (y1 > y0))[0]:
        gy, gx = np.mgrid[y0[i]:y1[i], x0[i]:x1[i]] + 0.5
        edge = lambda a, b: ((x[i, b] - x[i, a]) * (gy - y[i, a]) - (y[i, b] - y[i, a]) * (gx - x[i, a])) / areas[i]
        parts = np.stack([edge(1, 2), edge(2, 0), edge(0, 1)], -1)
        own = parts @ at[i, :, 2]
        shown = (parts >= 0).all(-1) & (own > deep[y0[i]:y1[i], x0[i]:x1[i]])
        if not shown.any():
            continue
        parts = parts[shown]
        seen, whole = leaf.at(parts @ uv[i])
        solid = whole > 0.5
        rows, columns = (v[solid] for v in np.nonzero(shown))
        rows, columns, parts = rows + y0[i], columns + x0[i], parts[solid]
        color[rows, columns] = seen[solid] * (parts @ light[i])[:, None]
        n = unit(parts @ normal[i])
        facing[rows, columns] = n * np.where(n[:, 2:] < 0, -1, 1)
        deep[rows, columns] = own[shown][solid]
    there = np.isfinite(deep)
    for _ in range(round(wider * scale)):
        for by, axis in ((1, 0), (-1, 0), (1, 1), (-1, 1)):
            beside = np.roll(there, by, axis) & ~there
            for v in (color, facing, deep):
                v[beside] = np.roll(v, by, axis)[beside]
            there = there | beside
    small = lambda v: v.reshape(size[1], FINE, size[0], FINE, -1).sum((1, 3))
    count = small(there.astype(np.float32))
    share = 1 / np.maximum(count, 1)
    return (np.concatenate([small(color) * share, count / FINE**2], -1), unit(small(facing) + [0, 0, 1e-6]),
            (small(np.where(there, deep, 0)) * share)[..., 0])


def outline(points, corners):
    """A polygon with so many corners around all of them, from the lower left on against the clock."""
    points = np.unique(points, axis=0)
    turn = lambda o, a, b: (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    halves = []
    for some in (points, points[::-1]):
        half = []
        for p in some:
            while len(half) > 1 and turn(half[-2], half[-1], p) <= 0:
                half.pop()
            half.append(p)
        halves += half[:-1]
    shape = [np.asarray(p, float) for p in halves]
    while len(shape) > corners:
        # Leaves out the side that costs the least room, and has its neighbours meet.
        best = None
        for i in range(len(shape)):
            a, b, c, d = (shape[(i + k) % len(shape)] for k in range(4))
            one, two = b - a, c - d
            across = one[0] * two[1] - one[1] * two[0]
            if abs(across) < 1e-12:
                continue
            t = ((d - a)[0] * two[1] - (d - a)[1] * two[0]) / across
            meet = a + one * t
            more = abs(turn(b, c, meet))
            if t > 1 and np.dot(meet - d, two) > 0 and (best is None or more < best[0]):
                best = more, i, meet
        if best is None:
            break
        _, i, meet = best
        shape[(i + 1) % len(shape)] = meet
        del shape[(i + 2) % len(shape)]
    return np.array(shape)


def shoots(middles, weights, thick, most, rng):
    """The straight shoots of a twig as somebody sees it from the front: where each is, which way it goes, and what
    belongs to it. The longest is the first."""
    left, out, all_ = np.ones(len(middles), bool), [], weights.sum()
    while len(out) < most and weights[left].sum() > 0.1 * all_:
        some = np.nonzero(left)[0]
        best = (0, None)
        for a, b in rng.choice(some, (600, 2)):
            way = middles[b] - middles[a]
            if np.linalg.norm(way) < thick * 0.5:
                continue
            way = unit(way)
            off = middles[some] - middles[a]
            near = np.abs(off[:, 0] * way[1] - off[:, 1] * way[0]) < 0.35 * thick
            along = off[near] @ way
            # What lies beyond a gap is another shoot.
            order = np.sort(along)
            gaps = np.nonzero(np.diff(order) > 0.6 * thick)[0]
            starts, stops = np.concatenate([[0], gaps + 1]), np.concatenate([gaps, [len(order) - 1]])
            k = np.argmax(stops - starts)
            inside = (along >= order[starts[k]] - 1e-9) & (along <= order[stops[k]] + 1e-9)
            own = some[near][inside]
            if weights[own].sum() > best[0]:
                best = weights[own].sum(), (middles[a], way, own)
        if best[1] is None:
            break
        out.append(best[1])
        left[best[1][2]] = False
    return out


class Twig:
    """A twig as cards. Each is a shape in the space of the twig and its place in the picture."""

    def __init__(self, scan_parts, found, leaf, flat, rng):
        a, b = found["vertices"]
        at, normal, uv, index = scan_parts
        index = index[(index[:, 0] >= a) & (index[:, 0] < b)] - a
        at, normal, uv = (v[a:b].astype(float) for v in (at, normal, uv))
        corners = at[index]
        areas = np.linalg.norm(np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0]), axis=1) / 2
        centers = corners.mean(1)
        self.area = areas.sum()
        self.middle = middle = (centers * areas[:, None]).sum(0) / self.area
        axes = np.linalg.eigh(((centers - middle) * areas[:, None]).T @ (centers - middle))[1].T[::-1]
        axes[2] = np.cross(axes[0], axes[1])
        self.axes = axes
        inside = (corners - middle) @ axes.T
        # Each needle is round and thinner than a pixel, and a picture of many is smoother than one of them.
        facing = normal[index] @ axes.T * ([1, 1, 1] if flat else [0.6, 0.6, 1])
        thick = np.ptp(np.quantile((at - middle) @ axes[2], [0.02, 0.98]))
        piece = np.searchsorted(found["ends"], index[:, 0], side="right") - 1
        weights = np.bincount(piece, areas)
        middles = np.stack([np.bincount(piece, inside[..., k].mean(1) * areas) for k in (0, 1)], 1) / weights[:, None]
        ways = [] if flat else shoots(middles, weights, thick, 4, rng)
        # What is deep between the needles gets less light. The longest shoot is where the stem is.
        light = np.ones(corners.shape[:2])
        for place, way, own in ways:
            some = np.isin(piece, own)
            off = inside[some] - [*place, 0]
            away = np.hypot(off[..., 0] * way[1] - off[..., 1] * way[0], off[..., 2])
            light[some] = 0.55 + 0.45 * np.clip(away / (0.4 * thick), 0, 1)
        self.jobs = [(inside, facing, uv[index], light, np.eye(3), np.zeros(3), 7 if not flat else 6)]
        crossing = []
        for place, way, own in ways:
            some = np.isin(piece, own)
            view = np.array([[*way, 0], [0, 0, 1], [way[1], -way[0], 0]])
            base = np.array([*place, 0])
            self.jobs.append(((inside[some] - base) @ view.T, facing[some] @ view.T, uv[index][some], light[some], view, base, 4))
            # And across, for whoever looks along it: a part of it as long as it is thick, a third from its tip.
            along = (inside[some].mean(1)[:, :2] - place) @ way
            tip = np.quantile(along, [0.02, 0.98])
            at = tip[1] * 0.62 + tip[0] * 0.38
            few = np.nonzero(some)[0][np.abs(along - at) < 0.35 * thick]
            view = np.array([[-way[1], way[0], 0], [0, 0, 1], [*way, 0]])
            base = np.array([*(place + way * at), 0])
            crossing.append(((inside[few] - base) @ view.T, facing[few] @ view.T, uv[index][few], light[few], view, base, 4))
        self.jobs += crossing
        self.leaf = leaf
        self.cards, self.plain = [], []

    def shapes(self):
        """The polygon of each card, in metres."""
        for at, *_, corners in self.jobs:
            points = at[..., :2].reshape(-1, 2)
            if corners == 4:
                # A few needles that stand out are not worth a card twice as high.
                (x0, y0), (x1, y1) = np.quantile(points, 0.004, 0), np.quantile(points, 0.996, 0)
                yield np.array([[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
            else:
                yield outline(points, corners)


def pack(sizes, side):
    """Where rectangles go in a square, or nothing if they do not fit."""
    x = y = row = 0
    out = {}
    for i in sorted(range(len(sizes)), key=lambda i: -sizes[i][1]):
        w, h = sizes[i]
        if x + w > side:
            x, y, row = 0, y + row, 0
        if w > side or y + h > side:
            return None
        out[i] = (x, y)
        x, row = x + w, max(row, h)
    return out


def spread(color, normal, times=24):
    """Gives clear pixels what is beside them, so that smaller sizes have no dark rims."""
    known = color[..., 3] > 0.02
    for _ in range(times):
        total, count = np.zeros((*known.shape, 6)), np.zeros(known.shape)
        both = np.concatenate([color[..., :3], normal], -1) * known[..., None]
        for dy, dx in ((0, 1), (0, -1), (1, 0), (-1, 0)):
            total += np.roll(both, (dy, dx), (0, 1))
            count += np.roll(known, (dy, dx), (0, 1))
        new = ~known & (count > 0)
        both = total[new] / count[new][:, None]
        color[new, :3], normal[new] = both[:, :3], both[:, 3:]
        known |= new
    mean = (color[..., :3] * color[..., 3:]).sum((0, 1)) / color[..., 3].sum()
    color[~known, :3] = mean
    normal[~known] = [0, 0, 1]
    return color, unit(normal)


def atlas(twigs, side, wider):
    """Draws the cards of all twigs into one picture. Returns it and the picture of directions."""
    shapes = [(twig, job, shape) for twig in twigs for job, shape in zip(twig.jobs, twig.shapes())]
    per_metre, places = 6000.0, None
    gap = 3
    while places is None:
        per_metre *= 0.985
        sizes = [tuple(np.ceil(np.ptp(shape, 0) * per_metre).astype(int) + 2 * gap) for *_, shape in shapes]
        places = pack(sizes, side)
    color, normal = np.zeros((side, side, 4)), np.zeros((side, side, 3)) + [0, 0, 1]
    for i, (twig, (at, facing, uv, light, view, base, corners), shape) in enumerate(shapes):
        low = shape.min(0) - gap / per_metre
        (w, h), (x, y) = sizes[i], places[i]
        own, ways, deep = draw(at, facing, uv, light, twig.leaf, low, (w, h), per_metre, wider)
        color[y:y + h, x:x + w], normal[y:y + h, x:x + w] = own, ways
        there = own[..., 3] > 0.3
        to_uv = lambda p: np.stack([x + (p[:, 0] - low[0]) * per_metre, y + h - (p[:, 1] - low[1]) * per_metre], 1) / side
        if corners > 4:
            # Bends as the twig does: how deep it is, as a smooth function of the place.
            rows, columns = np.nonzero(there)
            px = low[0] + (columns + 0.5) / per_metre
            py = low[1] + (h - rows - 0.5) / per_metre
            terms = lambda px, py: np.stack([np.ones_like(px), px, py, px * px, px * py, py * py], 1)
            bend = np.linalg.lstsq(terms(px, py), deep[there], rcond=None)[0]
            points = np.concatenate([shape, [shape.mean(0)]])
            most = np.quantile(np.abs(deep[there]), 0.95)
            z = np.clip(terms(*points.T) @ bend, -most, most)
            n = len(shape)
            fine = [[n, k, (k + 1) % n] for k in range(n)]
            coarse = [[0, k, k + 1] for k in range(1, n - 1)]
        else:
            points, z = shape, np.zeros(4)
            fine = coarse = [[0, 1, 2], [0, 2, 3]]
        inside = np.column_stack([points, z]) @ view + base
        twig.cards.append(dict(at=inside @ twig.axes + twig.middle, uv=to_uv(points), fine=np.array(fine),
                               coarse=np.array(coarse), across=view[0] @ twig.axes, face=view[2] @ twig.axes))
        if corners > 4:
            (x0, y0), (x1, y1) = shape.min(0), shape.max(0)
            points = np.array([[x0, y0], [x1, y0], [x1, y1], [x0, y1]])
            inside = np.column_stack([points, np.clip(terms(*points.T) @ bend, -most, most)]) @ view + base
        twig.plain.append(dict(at=inside @ twig.axes + twig.middle, uv=to_uv(points), plain=np.array([[0, 1, 2], [0, 2, 3]])))
    print(f"  {len(shapes)} pictures of twigs, {per_metre:.0f} pixels a metre")
    return spread(color, normal)


# ---- Trees --------------------------------------------------------------------------------------


class Shade:
    """How much of the light of the sky gets to a place in a crown."""

    CELL = 0.35

    def __init__(self, middles, areas):
        self.low = middles.min(0) - 1
        size = np.ceil((middles.max(0) + 1 - self.low) / self.CELL).astype(int)
        self.thick = np.zeros(size)
        np.add.at(self.thick, tuple(((middles - self.low) / self.CELL).astype(int).T), 0.5 * areas / self.CELL**3)
        rng = np.random.default_rng(0)
        way = unit(rng.normal(size=(48, 3)))
        way[:, 1] = np.abs(way[:, 1]) * 1.2 - 0.2
        self.ways = unit(way)

    def at(self, points):
        """From nearly zero, deep inside, to one."""
        sum_ = np.zeros(len(points))
        for way in self.ways:
            deep = np.zeros(len(points))
            for step in np.arange(0.6, 14) * self.CELL:
                cell = ((points + way * step - self.low) / self.CELL).astype(int)
                inside = ((cell >= 0) & (cell < self.thick.shape)).all(1)
                deep[inside] += self.thick[tuple(cell[inside].T)] * self.CELL
            sum_ += np.exp(-deep)
        return sum_ / len(self.ways)


def crown(found, twigs, version, larger, share, shade, middle, half, rng):
    """All copies of all twigs as triangles: places, directions, coordinates, light and corners."""
    out, start = [], 0
    for one in found:
        twig, places = twigs[one["name"]], one["places"]
        some = np.floor(np.arange(1, len(places[0]) + 1) * share) > np.floor(np.arange(len(places[0])) * share)
        size, turn, at = copies = tuple(v[some] for v in places)
        count = len(size)
        face = np.einsum("i,kij->kj", twig.axes[2], turn)
        face *= np.where(face[:, 1:2] < 0, -1, 1)
        own_light = rng.uniform(0.86, 1.1, count)
        cards = (twig.cards, twig.cards[:2], twig.plain[:2])[version]
        for card in cards:
            shape = card["at"]
            if version:
                shape = shape.mean(0) + (shape - shape.mean(0)) * larger
            places = put(shape, copies).reshape(-1, 3)
            n = len(card["at"])
            outward = unit((places - middle) / half)
            direction = unit(0.8 * np.repeat(face, n, 0) + 0.8 * outward + 0.25 * UP)
            light = np.repeat(own_light, n) * (0.4 + 0.6 * np.clip(shade.at(places) / 0.7, 0, 1))
            index = card[("fine", "coarse", "plain")[version]]
            index = np.concatenate([index, index[:, ::-1]])
            index = (index[None] + np.arange(count)[:, None, None] * n + start).reshape(-1, 3)
            out.append((places, direction, np.tile(card["uv"], (count, 1)), light, index))
            start += len(places)
    return [np.concatenate([part[k] for part in out]) for k in range(5)]


def encoded(picture):
    out = io.BytesIO()
    if picture.mode == "RGBA":
        picture.save(out, "PNG", optimize=True)
        return out.getvalue(), "image/png"
    picture.save(out, "JPEG", quality=88)
    return out.getvalue(), "image/jpeg"


class Family:
    """What the trees of one scan share."""

    def __init__(self, folder, name):
        self.scan, self.name, self.folder = Large(folder / name), name, folder / name
        self.twigs, self.shapes, self.found = {}, {}, {}

    def grow(self, mesh, material):
        """Finds the twigs of a tree."""
        for number, at, normal, uv, index in self.scan.parts(mesh):
            if self.scan.file["materials"][number]["name"].endswith("_" + material):
                parts = at, normal, uv, index.reshape(-1, 3).astype(np.int64)
                self.leaf = getattr(self, "leaf", None) or Leaf(self.folder, self.scan, number)
                self.found[mesh] = repeats(at, uv, parts[3])
                for one in self.found[mesh]:
                    first, last = one["vertices"]
                    shape = at[first:last].astype(float)
                    if one["name"] in self.twigs:
                        # It was drawn from a copy in another tree, so its places here start from that one.
                        size, turn, to = fit(self.shapes[one["name"]], shape[None])
                        off = np.abs(put(self.shapes[one["name"]], (size, turn, to))[0] - shape).max()
                        assert off < 0.005, "a twig that is another"
                        sizes, turns, tos = one["places"]
                        one["places"] = (size * sizes, turn[0] @ turns,
                                         sizes[:, None] * np.einsum("i,kij->kj", to[0], turns) + tos)
                    else:
                        flat = material == "leaves"
                        self.twigs[one["name"]] = Twig(parts, one, self.leaf, flat, np.random.default_rng(1))
                        self.shapes[one["name"]] = shape
        some = self.found[mesh]
        print(f"{self.name}, mesh {mesh}: {sum(len(f['places'][0]) for f in some)} twigs of {len(some)} kinds")

    def pictures(self, side):
        color, normal = atlas(list(self.twigs.values()), side, WIDER[self.name][0])
        rgb = np.clip(color[..., :3] * BRIGHTER[self.name], 0, 1) ** (1 / 2.2)
        both = np.concatenate([rgb, color[..., 3:]], -1)
        self.color = Image.fromarray(np.round(both * 255).astype(np.uint8), "RGBA")
        self.normal = Image.fromarray(np.round((normal * 0.5 + 0.5) * 255).astype(np.uint8), "RGB")


# This trunk has no places in its picture. The same one of another scan, which is taller, has them.
BORROWED = {("fir_tree_01", 2): ("pine_tree_01", 2)}


def bent_to(at, normal, uv, index, goal):
    """A trunk that follows another from where they part, a few metres up."""
    part = 3.0
    def stem(points):
        rows = np.linspace(part, points[:, 1].max(), 40)
        some = [points[np.argsort(np.abs(points[:, 1] - y))[:26]] for y in rows]
        return [np.array([s[:, k].mean() for s in some]) for k in (1, 0, 2)]
    (y0, *own), (y1, *new) = stem(at), stem(goal)
    high = at[:, 1] > part
    up = part + (at[:, 1] - part) * (goal[:, 1].max() - part) / (at[:, 1].max() - part)
    out = at.copy()
    fade = np.clip((at[:, 1] - part) / 1.5, 0, 1)
    out[high, 1] = up[high]
    for k, a, b in zip((0, 2), own, new):
        out[:, k] += (np.interp(up, y1, b) - np.interp(at[:, 1], y0, a)) * fade
    return out, normal, uv, index


class Large(Scan):
    """A scan that is not read before somebody asks for it."""

    def parts(self, mesh):
        for part in self.file["meshes"][mesh]["primitives"]:
            has = part["attributes"]
            index = self.read(part["indices"])
            if "TEXCOORD_0" in has:
                yield part["material"], *(self.read(has[k]) for k in ("POSITION", "NORMAL", "TEXCOORD_0")), index
                continue
            name, other = BORROWED[self.folder.name, mesh]
            other = [p for p in Large(self.folder.parent / name).parts(other) if len(p[4]) == len(index)]
            [(_, *shape)] = other
            yield part["material"], *bent_to(*shape, self.read(has["POSITION"]))

    def __init__(self, folder):
        path = folder / f"{folder.name}.gltf"
        self.folder, self.file = folder, json.loads(path.read_text())
        self.data = np.memmap(folder / self.file["buffers"][0]["uri"], np.uint8, "r")


def grown(parts, way, high, stem):
    """The same tree if it had grown another way, see TREES."""
    mirror, taller, wider, turned, leans, upright = way
    out = []
    for *before, at, normal, uv, light, index in parts:
        up = np.clip(at[:, 1] / high, 0, 1)
        s, c = np.sin(turned * up), np.cos(turned * up)
        spin = lambda v: np.stack([(c * v[:, 0] + s * v[:, 2]) * mirror, v[:, 1], c * v[:, 2] - s * v[:, 0]], 1)
        at = at.copy()
        for k in (0, 2):
            at[:, k] -= upright * np.interp(at[:, 1], stem[:, 1], stem[:, k])
        at = spin(at) * [wider, taller, wider]
        at[:, 0] += leans * np.sin(np.pi * up)
        out.append((*before, at, spin(normal) / [wider, taller, wider], uv, light, index[:, ::mirror]))
    return out


def slimmer(part, stray, thin, every):
    """Branches with fewer triangles. Each is a tube of rings, and most of them lie where its neighbours would have it
    anyway. Those go that are nowhere further from there than `stray`. Of tubes thinner than `thin` one in `every` stays,
    and is as much thicker. What is no tube stays what it is."""
    *before, at, normal, uv, light, index = part
    ends = loose(index, len(at))
    piece = np.searchsorted(ends, index[:, 0], side="right") - 1
    order = np.argsort(piece, kind="stable")
    starts = np.searchsorted(piece[order], np.arange(len(ends)))
    keep, out, slim = np.zeros(len(at), bool), [], 0
    at = at.copy()
    for i, first in enumerate(ends[:-1]):
        own = index[order[starts[i]:starts[i + 1]]] - first
        count, wide = ends[i + 1] - first, int(own[0].max()) - 1
        span = own[own.max(1) < 2 * wide]
        rings = count // max(wide, 1)
        spans = (rings - 1) * len(span)
        whole = (span[None] + (np.arange(rings - 1) * wide)[:, None, None]).reshape(-1, 3) if wide > 2 and rings > 2 else own[:0]
        if not len(whole) or len(own) < spans or not np.array_equal(np.unique(whole, axis=0), np.unique(own[:spans], axis=0)):
            keep[first:first + count] = True
            out.append(own + first)
            continue
        places = at[first:first + rings * wide].reshape(rings, wide, 3)
        middles = places.mean(1, keepdims=True)
        if 2 * np.linalg.norm(places - middles, axis=2).mean() < thin:
            slim += 1
            if slim % every:
                continue
            at[first:first + rings * wide] = (middles + (places - middles) * every).reshape(-1, 3)
        places = at[first:first + rings * wide].reshape(rings, -1)
        stay, open_ = {0, rings - 1}, [(0, rings - 1)]
        while open_:
            a, b = open_.pop()
            if b - a < 2:
                continue
            middle = places[a + 1:b]
            along = places[b] - places[a]
            # Each corner of a ring moves along its own line between the rings that stay.
            share = np.clip((middle - places[a]) @ along / max(along @ along, 1e-12), 0, 1)
            off = (middle - places[a] - share[:, None] * along).reshape(len(middle), wide, 3)
            off = np.linalg.norm(off, axis=2).max(1)
            if off.max() > stray:
                worst = a + 1 + int(off.argmax())
                stay.add(worst)
                open_ += [(a, worst), (worst, b)]
        stay = np.array(sorted(stay)) * wide + first
        keep[(stay[:, None] + np.arange(wide)).ravel()] = True
        keep[first + rings * wide:first + count] = True
        low, high = stay[:-1, None, None], stay[1:, None, None]
        out.append(np.where(span[None] < wide, span[None] + low, span[None] - wide + high).reshape(-1, 3))
        # And its tip.
        out.append(own[spans:] + first)
    index = (np.cumsum(keep) - 1)[np.concatenate(out)]
    return (*before, at[keep], normal[keep], uv[keep], light[keep], index)


def coarser(part, stray):
    """The same surface with fewer triangles, nowhere further than about `stray` from where it was. Bumps of the bark go
    that would be smaller than a pixel. Corners move onto their neighbours, those first for which that changes least
    (Garland and Heckbert 1997), and many at a time that have nothing to do with each other."""
    *before, at, normal, uv, light, index = part
    # Along a seam of the picture two vertices are at one place.
    places, place = np.unique(np.round(at / 1e-5).astype(np.int64), axis=0, return_inverse=True)
    places, place = places * 1e-5, place.ravel()
    count = len(places)
    index = index[np.ptp(np.sort(place[index], 1), 1) > 0]

    def across(corners):
        return np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0])

    faces = across(places[place[index]])
    areas = np.linalg.norm(faces, axis=1)
    planes = np.column_stack([unit(faces), -(unit(faces) * places[place[index[:, 0]]]).sum(1)])
    errors, weights = np.zeros((count, 4, 4)), np.zeros(count)
    for k in range(3):
        np.add.at(errors, place[index[:, k]], areas[:, None, None] * planes[:, :, None] * planes[:, None])
        np.add.at(weights, place[index[:, k]], areas)
    while True:
        corners = place[index]
        index = index[(corners != np.roll(corners, 1, 1)).all(1)]
        corners = place[index]
        ways = np.concatenate([index[:, [a, b]] for a, b in ((0, 1), (1, 0), (1, 2), (2, 1), (2, 0), (0, 2))])
        ends = place[ways]
        # The rim of a hole stays.
        _, first, often = np.unique(np.sort(ends, 1) @ [count, 1], return_index=True, return_counts=True)
        rim = np.zeros(count, bool)
        rim[ends[first[often < 4]]] = True
        # Every vertex at a place needs one of its own to go to at the other.
        ways = np.unique(ways, axis=0)
        ends = place[ways]
        known, which, arrive = np.unique(ends @ [count, 1], return_index=True, return_counts=True)
        a, b = ends[which].T
        leave = np.bincount(place[np.unique(index)], minlength=count)
        single = np.unique(np.column_stack([ways[:, 0], ends[:, 1]]), axis=0)
        single = np.bincount(np.searchsorted(known, place[single[:, 0]] * count + single[:, 1]), minlength=len(known))
        where = np.column_stack([places[b], np.ones(len(b))])
        cost = np.einsum("ni,nij,nj->n", where, errors[a] + errors[b], where) / (weights[a] + weights[b])
        may = ~rim[a] & (arrive == leave[a]) & (single == leave[a]) & (cost < stray**2)
        a, b, cost = a[may], b[may], cost[may]
        best = np.lexsort([cost, a])
        best = best[np.unique(a[best], return_index=True)[1]]
        a, b, cost = a[best], b[best], cost[best]
        goal, order = np.arange(count), np.full(count, np.inf)
        goal[a] = b
        # None may turn a triangle over.
        old = across(places[corners])
        for k in range(3):
            moved = corners.copy()
            moved[:, k] = goal[corners[:, k]]
            stays = (moved != np.roll(moved, 1, 1)).all(1)
            new = across(places[moved])
            turned = (new * old).sum(1) < 0.3 * np.linalg.norm(new, axis=1) * np.linalg.norm(old, axis=1)
            goal[corners[stays & turned, k]] = corners[stays & turned, k]
        some = goal[a] != a
        order[a[some]] = np.argsort(np.argsort(cost[some]))
        least = np.full(count, np.inf)
        around = order[corners].min(1)
        for k in range(3):
            np.minimum.at(least, corners[:, k], around)
        goes = np.isfinite(order) & (order == least)
        if not goes.any():
            break
        errors_, weights_ = errors[goes], weights[goes]
        np.add.at(errors, goal[goes], errors_)
        np.add.at(weights, goal[goes], weights_)
        to = np.arange(len(at))
        some = goes[ends[:, 0]] & (goal[ends[:, 0]] == ends[:, 1])
        to[ways[some, 0]] = ways[some, 1]
        index = to[index]
    keep = np.zeros(len(at), bool)
    keep[index] = True
    return (*before, at[keep], normal[keep], uv[keep], light[keep], (np.cumsum(keep) - 1)[index])


def surface(part):
    corners = part[1][part[5]]
    return np.linalg.norm(np.cross(corners[:, 1] - corners[:, 0], corners[:, 2] - corners[:, 0]), axis=1).sum()


def fewer(part, stray, thin, every):
    """What stands for some of the wood of a tree in one of its versions."""
    out = slimmer(part, stray, thin, every)
    if len(out[5]) == len(part[5]):
        # A trunk with its limbs. Somebody may stand right before the finest. And what is thin must not vanish.
        stray = stray if every > 1 else stray / 3
        while surface(out := coarser(part, stray)) < 0.85 * surface(part):
            stray *= 0.7
    return out


def tree(name, family, mesh, material, size, thin, way):
    scan, rng = family.scan, np.random.default_rng(mesh + 1)
    found = family.found[mesh]
    middles = np.concatenate([put(family.twigs[f["name"]].middle[None], f["places"])[:, 0] for f in found])
    areas = np.concatenate([family.twigs[f["name"]].area * f["places"][0] ** 2 for f in found])
    shade = Shade(middles, areas)
    low, high = np.quantile(middles, 0.03, 0), np.quantile(middles, 0.97, 0)
    middle, half = (low + high) / 2 - [0, (high - low)[1] * 0.12, 0], np.maximum((high - low) / 2, 0.5)
    wood = []
    for number, at, normal, uv, index in scan.parts(mesh):
        if not scan.file["materials"][number]["name"].endswith("_" + material):
            light = 0.45 + 0.55 * np.clip(shade.at(at.astype(float)) / 0.7, 0, 1)
            wood.append((number, at.astype(float), normal.astype(float), uv, light, index.reshape(-1, 3)))
    leaves = [crown(found, family.twigs, version, larger, share, shade, middle, half, np.random.default_rng(mesh))
              for version, (share, larger) in enumerate(((1, 1), (1, WIDER[family.name][1]), FAR[family.name]))]
    if way != AS_IT_IS:
        [trunk] = [part[1] for part in wood if scan.file["materials"][part[0]]["name"].endswith("_trunk")]
        rows = np.linspace(0.05, trunk[:, 1].max() * 0.8, 12)
        stem = np.array([trunk[np.abs(trunk[:, 1] - y) < 0.12].mean(0) for y in rows])
        # Where it forks there is no middle. A smooth line does.
        stem = np.stack([np.polyval(np.polyfit(rows, stem[:, k], 3), rows) if k != 1 else rows for k in range(3)], 1)
        stem -= [stem[0, 0], 0, stem[0, 2]]
        top = high[1]
        wood, leaves = grown(wood, way, top, stem), grown(leaves, way, top, stem)
    # The first two that are simpler have the same leaves.
    leaves.insert(1, leaves[1])
    woods = [wood]
    for stray, (most, every) in zip(STRAYS, THIN):
        some = [fewer(part, stray / size, most / size, every) for part in wood]
        woods.append([min(new, old, key=lambda part: len(part[5])) for new, old in zip(some, woods[-1])])
    del woods[0]
    out, images, materials, meshes, triangles = File(), [], [], [], []
    everything = np.concatenate([part[1] for part in wood] + [leaves[0][0]])
    low, high = everything.min(0), everything.max(0)
    span = float((high - low).max())

    places = {}

    def image(data, mime):
        # Bark and dead branches have the same ones.
        if data not in places:
            places[data] = len(images)
            images.append(dict(bufferView=out.view(data), mimeType=mime))
        return places[data]

    def picture(info, quality):
        return dict(index=image(*scan.picture(info, quality)), **{k: v for k, v in info.items() if k in ("extensions", "texCoord")})

    for number, *_ in wood:
        old = scan.file["materials"][number]
        pbr = old["pbrMetallicRoughness"]
        materials.append(dict(name=old["name"], normalTexture=picture(old["normalTexture"], 88), pbrMetallicRoughness=dict(
            baseColorTexture=picture(pbr["baseColorTexture"], 88), metallicFactor=0, roughnessFactor=0.9)))
    color = dict(index=image(*encoded(family.color)))
    materials.append(dict(
        name="leaves", alphaMode="MASK", alphaCutoff=0.4, normalTexture=dict(index=image(*encoded(family.normal))),
        pbrMetallicRoughness=dict(baseColorTexture=color, metallicFactor=0, roughnessFactor=0.7),
        extensions=dict(KHR_materials_diffuse_transmission=dict(
            diffuseTransmissionFactor=thin, diffuseTransmissionColorFactor=[1.0, 1.0, 0.55], diffuseTransmissionColorTexture=color))))

    def primitive(number, at, normal, uv, light, index):
        at = np.round((at - low) / span * 65535).clip(0, 65535).astype(np.uint16)
        normal = np.round(unit(normal) * 127).astype(np.int8)
        whole = uv.min() >= 0 and uv.max() <= 1
        light = np.repeat(np.round(np.clip(light, 0, 1) * 255).astype(np.uint8)[:, None], 3, 1)
        return dict(material=number, indices=out.accessor(
            index.reshape(-1, 1), np.uint16 if len(at) < 65536 else np.uint32, False, target=34963), attributes=dict(
            POSITION=out.accessor(at, np.uint16, True, 1, min=(at.min(0) / 65535).tolist(), max=(at.max(0) / 65535).tolist()),
            NORMAL=out.accessor(normal, np.int8, True, 1),
            TEXCOORD_0=out.accessor(np.round(uv * 65535) if whole else uv, np.uint16 if whole else np.float32, whole),
            COLOR_0=out.accessor(light, np.uint8, True, 1)))

    known, crowns = {}, [primitive(len(wood), *part) for part in (leaves[0], leaves[1], leaves[3])]
    crowns.insert(1, crowns[1])
    for version in range(4):
        primitives = []
        for k, part in enumerate(woods[version]):
            # What stays the same is in the file once.
            same = (k, len(part[5]))
            if same not in known:
                known[same] = primitive(k, *part[1:])
            primitives.append(known[same])
        meshes.append(dict(name=f"{name}_{version}", primitives=[*primitives, crowns[version]]))
        triangles.append(len(leaves[version][4]) // 2)
    place = dict(translation=(low * size).tolist(), scale=[span * size] * 3)
    out.save(HERE / "models" / f"{name}.glb", dict(
        extensionsUsed=["KHR_mesh_quantization", "KHR_materials_diffuse_transmission", "KHR_texture_transform", "MSFT_lod"],
        extensionsRequired=["KHR_mesh_quantization"], scene=0, scenes=[dict(nodes=[0])],
        nodes=[dict(name=name, mesh=0, **place, extensions=dict(MSFT_lod=dict(ids=[1, 2, 3]))),
               *(dict(name=f"{name}_far_{version}", mesh=version, **place) for version in (1, 2, 3))],
        meshes=meshes, materials=materials, images=images,
        textures=[dict(source=i, sampler=0) for i in range(len(images))], samplers=[dict(magFilter=9729, minFilter=9987)]))
    long = (HERE / "models" / f"{name}.glb").stat().st_size
    print(f"{name}: {[sum(len(p[5]) for p in some) for some in woods]} of {sum(len(p[5]) for p in wood)} triangles of wood, {triangles} of leaves, {long / 1e6:.1f} MB, "
          f"{np.round((high - low) * size, 1).tolist()} m")


def main(folder, wanted):
    of_scan = {}
    for name, (scan, *_) in TREES.items():
        of_scan.setdefault(scan, []).append(name)
    for scan, names in of_scan.items():
        if wanted and not set(names) & set(wanted):
            continue
        family = Family(folder, scan)
        # All of them, so that the picture of the twigs is the same whichever trees are made.
        for name in {TREES[name][1]: name for name in names}.values():
            family.grow(TREES[name][1], TREES[name][2])
        family.pictures(ATLAS.get(TREES[names[0]][2], LARGE))
        for name in names:
            if not wanted or name in wanted:
                tree(name, family, *TREES[name][1:])


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    main(Path(sys.argv[1]), sys.argv[2:])
