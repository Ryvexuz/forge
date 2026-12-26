#!/usr/bin/env python3
"""Draws the pictures of the ready-made surfaces out of nothing but numbers. Needs numpy and Pillow.

    make_pictures.py [NAME ...]

Each surface gets three pictures that go on at their edges: NAME_color.jpg, NAME_relief.jpg (a normal map as in
glTF) and NAME_data.jpg with occlusion in red, roughness in green and height in blue. A height is drawn first, in
metres, and the colours follow from it.

Bricks, blocks, slabs, boards and roof tiles lie in a plain grid here. The node `surface` lays them in rows and takes
another one for each place, so the middle of every joint has to be the same everywhere.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFile

# Pillow keeps a whole file in this many bytes while it writes one.
ImageFile.MAXBLOCK = 1 << 24
HERE = Path(__file__).parent / "pictures"
SIDE = 1024
FINE = 2  # everything is drawn larger by this and then made smaller, for smooth edges
N = SIDE * FINE


# ---- Chance that goes on at the edges ----

def rng(*seed):
    return np.random.default_rng([s if isinstance(s, int) else sum(map(ord, s)) for s in seed])


def waves(seed, low, high, slope=1.0, stretch=(1.0, 1.0)):
    """Noise with waves of `low` to `high` to a picture. Fine ones are weaker by `slope`. About -1 to 1."""
    fy, fx = np.fft.fftfreq(N, 1 / N)[:, None], np.fft.rfftfreq(N, 1 / N)[None]
    f = np.hypot(fx * stretch[0], fy * stretch[1])
    f[0, 0] = 1
    band = np.where((f >= low) & (f <= high), f ** (-1 - slope), 0)
    band[0, 0] = 0
    white = np.fft.rfft2(rng(seed).standard_normal((N, N)))
    out = np.fft.irfft2(white * band, (N, N))
    return out / (out.std() * 2.2)


def blur(a, pixels):
    fy, fx = np.fft.fftfreq(N)[:, None], np.fft.rfftfreq(N)[None]
    soft = np.exp(-2 * (np.pi * pixels) ** 2 * (fx * fx + fy * fy))
    return np.fft.irfft2(np.fft.rfft2(a) * soft, (N, N))


def step(low, high, x):
    t = np.clip((x - low) / (high - low), 0, 1)
    return t * t * (3 - 2 * t)


def moved(a, dx, dy):
    """`a` as seen from places that are some pixels away."""
    y, x = np.mgrid[0:N, 0:N]
    x, y = x + dx, y + dy
    i, k = np.floor(x).astype(int), np.floor(y).astype(int)
    u, v = x - i, y - k
    at = lambda k, i: a[k % N, i % N]
    return (at(k, i) * (1 - u) + at(k, i + 1) * u) * (1 - v) + (at(k + 1, i) * (1 - u) + at(k + 1, i + 1) * u) * v


def cells(seed, across, down):
    """Distance to the nearest of some points, how far the next one is behind, and the number of the nearest."""
    r = rng(seed)
    gy, gx = np.mgrid[0:down, 0:across]
    px, py = (gx + r.uniform(0.05, 0.95, gx.shape)) / across, (gy + r.uniform(0.05, 0.95, gx.shape)) / down
    y, x = np.mgrid[0:N, 0:N] / N
    ci, ck = (x * across).astype(int), (y * down).astype(int)
    first, second = np.full((N, N), 9.0), np.full((N, N), 9.0)
    who = np.zeros((N, N), int)
    for dk in range(-2, 3):
        for di in range(-2, 3):
            i, k = ci + di, ck + dk
            wi, wk = i % across, k % down
            d = np.hypot((px[wk, wi] + (i - wi) / across - x) * across, (py[wk, wi] + (k - wk) / down - y) * down)
            near = d < first
            second = np.where(near, first, np.minimum(second, d))
            who = np.where(near, wk * across + wi, who)
            first = np.where(near, d, first)
    return first, second - first, who


def cracks(paths, wide):
    """Thin lines along paths of pixels, 0 to 1. They go on at the edges."""
    picture = Image.new("L", (N, N))
    pen = ImageDraw.Draw(picture)
    for path in paths:
        for dx in (-N, 0, N):
            for dy in (-N, 0, N):
                pen.line([(x + dx, y + dy) for x, y in path], 255, max(1, round(wide)))
    return np.clip(blur(np.asarray(picture, float) / 255, 0.35 * FINE) * 1.3, 0, 1)


def torn(r, x, y, turn, long, branches=2):
    """The way of a crack through something brittle: straight bits with sudden bends, and branches."""
    path, paths = [(x, y)], []
    at, steps = turn, max(int(long / (7 * FINE)), 3)
    for n in range(steps):
        at = turn + (at - turn) * 0.75 + r.normal(0, 0.42)
        x, y = x + np.cos(at) * 7 * FINE, y + np.sin(at) * 7 * FINE
        path.append((x, y))
        if branches and r.random() < 1.2 / steps:
            paths += torn(r, x, y, at + r.choice((-1, 1)) * r.uniform(0.5, 1.1), long * r.uniform(0.2, 0.5), branches - 1)
    return [path, *paths]


def paint(*stops):
    """Colours between those at some values, given as they look on a screen."""
    at = [s[0] for s in stops]
    return lambda x: np.stack([np.interp(x, at, [s[1][c] for s in stops]) for c in range(3)], -1)


def mix(a, b, share):
    return a + (np.asarray(b, float) - a) * np.asarray(share)[..., None]


# ---- Writing ----

def small(a):
    """The mean of what falls into each pixel."""
    if len(a) == SIDE:
        return a
    return a.reshape(SIDE, FINE, SIDE, FINE, -1).mean((1, 3))


def save(name, metres, height, color, rough, deep=1.0, bend=1.0, quality=88, even=0.0):
    """`metres` are the sides of the picture, `deep` is how dark hollows are. `even` takes away that share of what
    is broad and dark or bright, which would show from afar how often the picture is there."""
    HERE.mkdir(exist_ok=True)
    wide, tall = metres if isinstance(metres, tuple) else (metres, metres)
    per = N / wide
    open_ = np.ones((N, N))
    for pixels, much in ((3 * FINE, 1.1), (10 * FINE, 0.9), (34 * FINE, 0.5)):
        under = np.clip(blur(height, pixels) - height, 0, None) * per / pixels
        open_ *= 1 - np.clip(under * much * deep, 0, 0.7)
    sx = (np.roll(height, -1, 1) - np.roll(height, 1, 1)) * N / (2 * wide) * bend
    # Down in the picture is up in the relief.
    sy = (np.roll(height, -1, 0) - np.roll(height, 1, 0)) * N / (2 * tall) * bend
    long = np.sqrt(sx * sx + sy * sy + 1)
    normal = np.stack([-sx / long, sy / long, 1 / long], -1) * 0.5 + 0.5
    normal = small(normal)
    low, high = np.percentile(height, (0.2, 99.8))
    data = np.stack([open_, rough, (height - low) / (high - low)], -1)
    # A little of the occlusion is in the colour too, since light between small things is never quite even.
    color = np.asarray(color) * (0.6 + 0.4 * open_[..., None])
    if even:
        light = color.mean(-1)
        color = color * ((light.mean() / blur(light, N / 14)) ** even)[..., None]
    for kind, picture in (("color", color), ("relief", normal), ("data", data)):
        picture = Image.fromarray((np.clip(small(picture), 0, 1) * 255 + 0.5).astype(np.uint8))
        picture.save(HERE / f"{name}_{kind}.jpg", quality=quality, subsampling=0 if kind != "color" else 2, optimize=True)
    size = sum((HERE / f"{name}_{kind}.jpg").stat().st_size for kind in ("color", "relief", "data"))
    print(f"{name:10} {size / 1e6:.2f} MB, height {low * 1000:.1f} to {high * 1000:.1f} mm")


# ---- Things that lie side by side ----

class Grid:
    """Places in metres within each cell of a plain grid, and chance for each cell."""

    def __init__(self, seed, metres, across, down):
        self.wide, self.tall = metres[0] / across, metres[1] / down
        self.random, self.shape = rng(seed), (down, across)
        y, x = (np.mgrid[0:N, 0:N] + 0.5) / N
        self.i, self.k = (x * across).astype(int), (y * down).astype(int)
        self.x, self.y = (x * across % 1 - 0.5) * self.wide, (y * down % 1 - 0.5) * self.tall
        # Metres to the middle of the joint.
        self.edge = np.minimum(self.wide / 2 - abs(self.x), self.tall / 2 - abs(self.y))

    def chance(self, low=0.0, high=1.0):
        return self.random.uniform(low, high, self.shape)[self.k, self.i]

    def body(self, joint, corner, ragged=0.0):
        """Metres inside of a rectangle with round corners. Every one is a little smaller in its own way."""
        spare = joint * 0.45
        left, right, up, down = (self.chance(0, spare) for _ in range(4))
        dx = np.maximum(-self.wide / 2 + joint / 2 + left - self.x, self.x - self.wide / 2 + joint / 2 + right)
        dy = np.maximum(-self.tall / 2 + joint / 2 + up - self.y, self.y - self.tall / 2 + joint / 2 + down)
        r = corner * (0.6 + 0.8 * self.chance())
        out = np.hypot(np.maximum(dx + r, 0), np.maximum(dy + r, 0)) + np.minimum(np.maximum(dx, dy) + r, 0) - r
        return -out + ragged

    def cracked(self, seed, share):
        """Cracks that go through some of them."""
        r, paths = rng("cracked", seed), []
        down, across = self.shape
        wide, tall = N / across, N / down
        for k in range(down):
            for i in range(across):
                if r.random() < share:
                    # From a point near one edge to somewhere at the opposite one.
                    x, turn = (i + r.uniform(0.15, 0.85)) * wide, np.pi / 2 + r.normal(0, 0.3)
                    whole = torn(r, x, k * tall, turn, tall * 1.1)
                    keep = lambda p: i * wide < p[0] < (i + 1) * wide and k * tall <= p[1] <= (k + 1) * tall
                    paths += [kept for kept in ([p for p in path if keep(p)] for path in whole) if len(kept) > 1]
        return cracks(paths, 1.3 * FINE)

    def still(self, metres):
        """1, and 0 in the middle of a joint, where neighbours meet that do not know each other."""
        return step(0, metres, self.edge)


def tilted(grid, much):
    """Each lies a little askew."""
    return grid.x * grid.chance(-much, much) + grid.y * grid.chance(-much, much)


def bricks():
    metres = (1.0, 1.0)
    g = Grid("bricks", metres, 4, 12)
    rough = waves(1, 8, 60, 0.7) * 0.0012 + waves(2, 30, 400, 0.4) * 0.0006
    inside = g.body(0.012, 0.006, rough * 1.6 + waves(3, 60, 300, 0.2) * 0.0006)
    face = step(-0.0005, 0.004, inside)
    # Holes, broken edges and cracks of the firing.
    pits = step(0.75, 1.25, waves(4, 60, 260, 0.3)) * g.chance(0.2, 1)
    chips = step(0.55, 1.0, waves(5, 10, 50, 0.6)) * step(0.022, 0.002, inside)
    crack = g.cracked(6, 0.03) * face
    sand = waves(7, 60, 480, 0.1)
    mortar = -0.0052 + (sand * 0.0007 + waves(8, 10, 60, 0.8) * 0.0012) * g.still(0.0035)
    brick = (0.002 * g.chance(-1, 1) + tilted(g, 0.006) + rough + sand * 0.00025 - pits * 0.0016
             - chips * 0.0045 - crack * 0.002)
    height = mortar * (1 - face) + brick * face
    kind = g.chance()
    burnt = paint((0, (0.41, 0.24, 0.19)), (0.35, (0.50, 0.30, 0.23)), (0.7, (0.56, 0.37, 0.29)), (0.9, (0.50, 0.36, 0.30)),
                  (1, (0.31, 0.24, 0.23)))(kind)
    color = burnt * (1 + 0.13 * waves(9, 4, 40, 0.8) + 0.09 * sand)[..., None]
    color = mix(color, color * 0.62, np.clip(pits + crack, 0, 1))
    color = mix(color, (0.60, 0.41, 0.32), chips * 0.7)
    # Lime from the joints has run over some.
    color = mix(color, (0.66, 0.60, 0.54), step(0.35, 1.3, waves(10, 3, 30, 0.8)) * 0.42 * g.chance(0.2, 1))
    lime = np.array([0.56, 0.53, 0.48]) * (1 + (0.12 * sand + 0.08 * waves(11, 6, 60, 0.7)) * g.still(0.0035))[..., None]
    save("bricks", metres, height, lime * (1 - face[..., None]) + color * face[..., None],
         0.93 - 0.08 * face + 0.03 * sand, 0.8)


def stones():
    metres = (1.8, 1.8)
    g = Grid("stones", metres, 3, 6)
    wobble = waves(20, 5, 26, 0.8) * 0.009 + waves(21, 26, 140, 0.8) * 0.003
    inside = g.body(0.024, 0.030, wobble)
    face = step(-0.001, 0.007, inside)
    round_ = -0.017 * np.exp(-np.clip(inside, 0, None) / g.chance(0.008, 0.020))
    # Split faces: planes that lean every way, one behind the other.
    split = np.full((N, N), 9.0)
    for n in range(5):
        lean = g.x * g.chance(-0.16, 0.16) + g.y * g.chance(-0.24, 0.24)
        split = np.minimum(split, g.chance(0.0, 0.014) + lean * 0.7 + waves(22 + n, 3, 20, 1.0) * 0.006)
    grain = waves(28, 60, 480, 0.15)
    coarse = waves(29, 14, 120, 0.7)
    pits = step(0.8, 1.6, waves(30, 25, 160, 0.4))
    stone = split + round_ + coarse * 0.0028 + grain * 0.0006 - pits * 0.0035
    mortar = -0.027 + (waves(31, 30, 400, 0.3) * 0.0012 + waves(32, 8, 40, 0.9) * 0.0025) * g.still(0.006)
    height = mortar * (1 - face) + (stone + 0.004) * face
    base = paint((0, (0.42, 0.40, 0.37)), (0.3, (0.50, 0.47, 0.42)), (0.6, (0.54, 0.51, 0.46)), (0.85, (0.47, 0.44, 0.42)),
                 (1, (0.55, 0.48, 0.38)))(g.chance())
    veins = waves(33, 2, 24, 0.9, (1.0, 2.6))
    color = base * (1 + 0.10 * veins + 0.10 * coarse + 0.11 * grain)[..., None]
    color = mix(color, (0.60, 0.50, 0.36), step(0.3, 1.4, waves(34, 3, 30, 0.9)) * 0.35)
    # Lichen in spots, and soot low in the hollows.
    lichen = step(0.75, 1.05, waves(35, 16, 90, 0.5) + 0.35 * waves(36, 2, 8, 0.8)) * step(-0.012, 0.0, height)
    color = mix(color, (0.60, 0.60, 0.51), lichen * 0.6)
    color = mix(color, (0.24, 0.22, 0.20), pits * 0.4)
    lime = np.array([0.40, 0.37, 0.33]) * (1 + 0.16 * waves(37, 30, 400, 0.2) * g.still(0.006))[..., None]
    save("stones", metres, height, lime * (1 - face[..., None]) + color * face[..., None],
         0.92 - 0.10 * face + 0.05 * grain, 0.75)


def paving():
    metres = (2.0, 2.0)
    g = Grid("paving", metres, 4, 4)
    inside = g.body(0.012, 0.007, waves(40, 6, 60, 0.7) * 0.0018)
    face = step(-0.0008, 0.0045, inside)
    grain, coarse = waves(41, 80, 480, 0.1), waves(42, 5, 60, 0.8)
    speck = step(0.95, 1.5, waves(43, 90, 300, 0.1))
    crack = g.cracked(44, 0.1) * face
    chips = step(0.5, 1.0, waves(45, 8, 50, 0.6)) * step(0.020, 0.001, inside)
    slab = (g.chance(-0.0016, 0.0016) + tilted(g, 0.004) - 0.003 * np.exp(-np.clip(inside, 0, None) / 0.004)
            + coarse * 0.0008 + grain * 0.00035 - speck * 0.0007 - crack * 0.003 - chips * 0.005)
    dirt = -0.0075 + (waves(46, 40, 400, 0.2) * 0.0012 + coarse * 0.001) * g.still(0.004)
    height = dirt * (1 - face) + slab * face
    base = paint((0, (0.43, 0.43, 0.42)), (0.5, (0.50, 0.49, 0.47)), (1, (0.56, 0.54, 0.50)))(g.chance())
    color = base * (1 + 0.09 * coarse + 0.10 * grain)[..., None]
    color = mix(color, (0.30, 0.30, 0.30), speck * 0.5 + crack * 0.6)
    color = mix(color, (0.64, 0.62, 0.58), chips * 0.5)
    stain = step(0.1, 1.3, waves(47, 3, 160, 0.55))
    color = mix(color, (0.35, 0.34, 0.31), stain * 0.40)
    # Old chewing gum and drops: round spots that everybody knows from pavements.
    r = rng("spots")
    y, x = np.mgrid[0:N, 0:N]
    for _ in range(6):
        cx, cy, size = r.uniform(0, N), r.uniform(0, N), r.uniform(4, 8) * FINE
        d = np.hypot((x - cx + N / 2) % N - N / 2, (y - cy + N / 2) % N - N / 2)
        color = mix(color, (0.28, 0.28, 0.27), step(size + 1.5, size - 1.5, d + 1.5 * coarse) * face * 0.45)
    soil = np.array([0.24, 0.21, 0.17]) * (1 + 0.25 * waves(48, 40, 400, 0.1) * g.still(0.004))[..., None]
    save("paving", metres, height, soil * (1 - face[..., None]) + color * face[..., None],
         0.95 - 0.17 * face + 0.05 * grain + 0.05 * stain * face, 1.0)


def planks():
    metres = (2.4, 1.2)
    g = Grid("planks", metres, 1, 8)
    inside = g.body(0.005, 0.003, waves(50, 4, 40, 0.8, (4.0, 1.0)) * 0.0006)
    face = step(-0.0003, 0.0022, inside)
    # The grain runs along the board and around its knots.
    along, across = g.x + g.chance(-9, 9), g.y
    bow = waves(51, 1, 7, 1.0, (1.0, 0.5)) * 0.016
    r = rng("knots")
    knot, ring, inner = np.zeros((N, N)), np.zeros((N, N)), np.zeros((N, N))
    for board in range(8):
        for _ in range(r.integers(1, 4)):
            cx, cy, size = r.uniform(-1.05, 1.05), r.uniform(-0.05, 0.05), r.uniform(0.006, 0.015)
            d = np.where(g.k == board, np.hypot((g.x - cx) * 0.55, g.y - cy), 9)
            knot = np.maximum(knot, step(size, size * 0.75, d))
            inner = np.where(d < size, 0.5 + 0.5 * np.cos(d / size * 11), inner)
            ring += np.sign(g.y - cy) * 0.022 * size / 0.012 * np.exp(-(d / (size * 3)) ** 2)
    heart = g.chance(-0.10, 0.10)
    year = (across + bow + ring - heart) * g.chance(130, 230)
    late = (0.5 + 0.5 * np.sin(2 * np.pi * year + 1.3 * waves(52, 2, 30, 0.8, (5.0, 1.0)))) ** 3
    fibre = waves(53, 20, 500, 0.15, (18.0, 1.0))
    split = step(1.35, 1.7, waves(54, 6, 220, 0.4, (26.0, 1.0)))
    wood = (g.chance(-0.0012, 0.0012) + g.y * g.chance(-0.012, 0.012) - g.y ** 2 * 0.25 - 0.0015 * np.exp(-np.clip(inside, 0, None) / 0.002)
            + late * 0.00035 + fibre * 0.00022 - split * 0.0018 + knot * 0.0005)
    height = -0.008 * (1 - face) + wood * face
    base = paint((0, (0.43, 0.31, 0.21)), (0.4, (0.51, 0.38, 0.26)), (0.75, (0.56, 0.43, 0.30)), (1, (0.49, 0.42, 0.34)))(g.chance())
    color = base * (1 - 0.20 * late + 0.10 * fibre + 0.07 * waves(55, 2, 14, 0.8, (3.0, 1.0)))[..., None]
    grey = step(-0.3, 1.2, waves(56, 2, 60, 0.8, (5.0, 1.0)))
    color = mix(color, (0.47, 0.44, 0.40), grey * 0.35)
    color = mix(color, (0.24, 0.15, 0.09), knot * (0.62 + 0.25 * inner))
    color = mix(color, (0.16, 0.11, 0.08), split * 0.75)
    # Two nails at each end.
    y, x = g.y, abs(g.x)
    for side in (-0.045, 0.045):
        d = np.hypot(x - 1.155, y - side)
        head = step(0.0046, 0.0038, d)
        color = mix(color, (0.22, 0.17, 0.15), step(0.020, 0.004, np.hypot((x - 1.155) * 0.4, y - side)) * 0.35)
        color = mix(color, (0.27, 0.22, 0.20), head)
        height -= step(0.0065, 0.0045, d) * 0.0009
    color = color * face[..., None] + np.array([0.09, 0.07, 0.055]) * (1 - face[..., None])
    save("planks", metres, height, color, 0.76 - 0.10 * late + 0.07 * fibre + 0.08 * grey, 0.8)


def roof():
    metres = (1.2, 1.2)
    g = Grid("roof", metres, 6, 8)
    # Each lies on those below it: thick at its lower end, and down to nothing at the upper one.
    down = g.y / g.tall + 0.5
    lower = 0.965 - 0.05 * (abs(g.x) / (g.wide / 2)) ** 2.6 + g.chance(-0.018, 0.018) + waves(60, 5, 60, 0.7) * 0.012
    side = g.wide / 2 - abs(g.x + g.chance(-0.001, 0.001))
    body = step(0.0, 0.03, lower - down) * step(0.0008, 0.0030, side + waves(61, 10, 80, 0.6) * 0.0005)
    grain, coarse = waves(62, 80, 480, 0.1), waves(63, 5, 70, 0.8)
    pits = step(0.9, 1.4, waves(64, 50, 240, 0.3))
    tile = 0.004 + 0.013 * down + g.chance(-0.0015, 0.0015) + g.x * g.chance(-0.02, 0.02) - 0.9 * g.x ** 2 \
        + coarse * 0.0006 + grain * 0.0003 - pits * 0.0009
    height = tile * body + 0.001 * (1 - body)
    base = paint((0, (0.36, 0.24, 0.20)), (0.3, (0.46, 0.29, 0.22)), (0.65, (0.52, 0.34, 0.26)), (0.9, (0.49, 0.37, 0.30)),
                 (1, (0.30, 0.26, 0.25)))(g.chance())
    color = base * (1 + 0.12 * coarse + 0.09 * grain)[..., None]
    # Weather runs down and stays above the lower edge.
    streak = step(0.0, 1.4, waves(65, 5, 120, 0.7, (1.0, 6.0)))
    color = mix(color, (0.27, 0.23, 0.20), streak * 0.4 + pits * 0.3)
    lichen = step(0.95, 1.2, waves(66, 14, 90, 0.4) + 0.4 * waves(67, 2, 8, 0.7))
    color = mix(color, (0.60, 0.59, 0.45), lichen * 0.7)
    color = color * (0.35 + 0.65 * body)[..., None] * (0.72 + 0.28 * step(0.0, 0.16, down))[..., None]
    save("roof", metres, height, color, 0.86 + 0.05 * grain + 0.05 * lichen, 1.0)


# ---- Things that lie about ----

def scatter(height, seed, count, sizes, metres, shape, sink=0.4, flat=0.6, rest=35):
    """Lays things on a height one after the other. Returns the height, who is where, and how high on it one is.

    `shape(random, x, y)` gives the height for places within -1 to 1, and nothing below zero counts.
    """
    r = rng(seed)
    height = height.copy()
    who, top = np.zeros((N, N), int), np.zeros((N, N))
    per = N / metres
    for number in range(1, count + 1):
        size = sizes[0] * (sizes[1] / sizes[0]) ** (r.random() ** 1.8)
        reach = int(size * per * 1.3) + 2
        cx, cy, turn = r.uniform(0, N), r.uniform(0, N), r.uniform(0, 2 * np.pi)
        ys, xs = np.arange(int(cy) - reach, int(cy) + reach), np.arange(int(cx) - reach, int(cx) + reach)
        x, y = np.meshgrid((xs - cx) / (size * per), (ys - cy) / (size * per))
        x, y = x * np.cos(turn) + y * np.sin(turn), y * np.cos(turn) - x * np.sin(turn)
        up = shape(r, x, y)
        at = np.ix_(ys % N, xs % N)
        ground = height[at]
        inside = up > 0
        if not inside.any():
            continue
        foot = np.percentile(ground[inside], rest) - sink * size * flat
        z = foot + up * size * flat
        put = inside & (z > ground)
        height[at] = np.where(put, z, ground)
        who[at] = np.where(put, number, who[at])
        top[at] = np.where(put, up, top[at])
    return height, who, top


def pebble(r, x, y):
    """Broken stone: a dome that some planes have cut."""
    long = r.uniform(0.62, 1.0)
    d = np.hypot(x, y / long)
    bent = sum(r.uniform(-0.09, 0.09) * np.cos(n * np.arctan2(y, x) + r.uniform(0, 6.3)) for n in (2, 3, 4))
    up = np.sqrt(np.clip(1 - (d / (0.95 + bent)) ** 2.4, 0, None))
    for _ in range(r.integers(2, 6)):
        a = r.uniform(0, 6.3)
        up = np.minimum(up, r.uniform(0.62, 0.98) - (x * np.cos(a) + y * np.sin(a)) * r.uniform(0.1, 0.55))
    return up


def leaf(r, x, y):
    wide = r.uniform(0.34, 0.5)
    half = wide * np.sqrt(np.clip(1 - x * x, 0, None)) * (1 - 0.35 * x)
    inside = np.clip(half - abs(y), 0, None)
    veins = 0.5 + 0.5 * np.cos((x * 1.0 + abs(y) * 1.1) * 26)
    curl = 0.25 + r.uniform(0.0, 0.5) * (abs(y) / wide) ** 2 + r.uniform(-0.12, 0.3) * x * x
    up = np.where(inside > 0, curl - 0.10 * step(0.035, 0.0, abs(y)) + 0.025 * veins, 0)
    return np.where(abs(x) < 1, up, 0)


def stony(who, count, seed, *colors):
    r = rng(seed)
    all_ = np.array(colors)
    pick = all_[r.integers(0, len(all_), count + 1)] * r.uniform(0.82, 1.15, (count + 1, 1))
    return pick[who]


def gravel():
    metres = 1.0
    ground = waves(70, 3, 30, 0.8) * 0.004 - 0.012
    count = 9000
    height, who, top = scatter(ground, "gravel", count, (0.006, 0.019), metres, pebble, 0.15, 0.6, 62)
    grain = waves(71, 60, 480, 0.2)
    height += grain * 0.0002
    color = stony(who, count, "gravel colors", (0.50, 0.49, 0.47), (0.56, 0.54, 0.51), (0.44, 0.42, 0.41), (0.60, 0.55, 0.47),
                  (0.49, 0.44, 0.40), (0.38, 0.38, 0.40))
    color = color * (1 + 0.10 * grain + 0.08 * waves(72, 20, 200, 0.3))[..., None]
    dust = step(0.45, 0.0, top)
    color = mix(color, (0.36, 0.33, 0.29), dust * 0.6)
    color[who == 0] = (0.27, 0.24, 0.20)
    save("gravel", metres, height, color, 0.86 + 0.05 * grain + 0.06 * dust, 0.7, 0.85, even=0.75)


def soil():
    metres = 1.4
    crumbs = waves(80, 20, 200, 0.45)
    ground = waves(81, 2, 14, 0.9) * 0.010 + crumbs * 0.0024 + waves(82, 120, 500, 0.0) * 0.0006
    clods, near, who_c = cells(83, 44, 44)
    ground += np.clip(0.55 - clods, 0, 1) * 0.006 * rng(84).random(44 * 44)[who_c]
    count = 420
    height, who, top = scatter(ground, "soil stones", count, (0.004, 0.024), metres, pebble, 0.35)
    leaves = 150
    height, fallen, _ = scatter(height, "soil leaves", leaves, (0.020, 0.042), metres, leaf, -0.02, 0.16)
    twigs = 60
    twig = lambda r, x, y: np.where((abs(x) < 1) & (abs(y - 0.06 * np.sin(3 * x + r.uniform(0, 6))) < 0.045), 0.9, 0.0)
    height, sticks, _ = scatter(height, "soil twigs", twigs, (0.03, 0.08), metres, twig, 0.0, 0.05)
    wet = step(-0.8, 0.9, waves(85, 2, 10, 0.9))
    color = mix(np.broadcast_to((0.31, 0.23, 0.16), (N, N, 3)), (0.41, 0.32, 0.23), wet)
    color = color * (1 + 0.17 * crumbs + 0.12 * waves(86, 100, 500, 0.0))[..., None]
    stones = stony(who, count, "soil colors", (0.50, 0.46, 0.41), (0.42, 0.38, 0.34), (0.56, 0.51, 0.44))
    color = np.where((who > 0)[..., None], mix(stones, (0.36, 0.28, 0.20), step(0.5, 0.0, top) * 0.7), color)
    brown = stony(fallen, leaves, "leaf colors", (0.47, 0.30, 0.15), (0.38, 0.23, 0.12), (0.55, 0.40, 0.20), (0.33, 0.22, 0.14),
                  (0.46, 0.38, 0.20))
    color = np.where((fallen > 0)[..., None], brown * (1 + 0.14 * waves(87, 30, 200, 0.4))[..., None], color)
    color = np.where((sticks > 0)[..., None], (0.27, 0.20, 0.14) * (1 + 0.2 * crumbs)[..., None], color)
    save("soil", metres, height, color, 0.95 - 0.16 * (fallen > 0) - 0.06 * (who > 0), 0.9, even=0.75)


def moss():
    metres = 1.0
    hills = waves(90, 2, 9, 0.9) * 0.012
    height = hills + waves(91, 20, 60, 0.5) * 0.002
    count = 5200
    tuft = lambda r, x, y: np.clip(1 - np.hypot(x, y / r.uniform(0.7, 1)), 0, 1) ** 0.6 * (0.93 + 0.07 * np.cos(
        np.arctan2(y, x) * r.integers(7, 15) + 9 * np.hypot(x, y) + r.uniform(0, 6)))
    height, who, top = scatter(height, "moss", count, (0.006, 0.017), metres, tuft, 0.55, 0.9)
    fine = waves(92, 110, 500, -0.1)
    height += fine * 0.0011
    r = rng("moss colors")
    each = r.random(count + 1)[who]
    green = paint((0, (0.15, 0.17, 0.07)), (0.35, (0.25, 0.28, 0.11)), (0.7, (0.36, 0.38, 0.16)), (1, (0.47, 0.46, 0.22)))
    color = green(np.clip(0.05 + 0.50 * top + 0.30 * each + 0.22 * waves(93, 2, 16, 0.7), 0, 1))
    color = color * (1 + 0.20 * fine)[..., None]
    dry = step(0.6, 1.5, waves(94, 3, 40, 0.8))
    color = mix(color, (0.42, 0.34, 0.17), dry * 0.5)
    save("moss", metres, height, color, 0.97 - 0.04 * top, 0.55, 0.8, even=0.75)


def concrete():
    metres = 2.0
    grain, soft = waves(100, 100, 500, 0.0), waves(101, 2, 16, 0.9)
    bubbles = np.zeros((N, N))
    r = rng("bubbles")
    for _ in range(420):
        cx, cy, size = r.uniform(0, N), r.uniform(0, N), (0.6 + 3.0 * r.random() ** 5) * FINE
        reach = int(size) + 3
        ys, xs = np.arange(int(cy) - reach, int(cy) + reach), np.arange(int(cx) - reach, int(cx) + reach)
        at = np.ix_(ys % N, xs % N)
        d = np.hypot(xs[None] - cx, ys[:, None] - cy)
        bubbles[at] = np.maximum(bubbles[at], step(size + 0.8, size - 0.6, d) * min(size / (2.5 * FINE), 1))
    trowel = waves(102, 5, 90, 0.7, (1.0, 3.0))
    r, paths = rng("concrete cracks"), []
    for _ in range(3):
        paths += torn(r, *r.uniform(0, N, 2), r.uniform(0, 6.3), N * r.uniform(0.2, 0.5), 2)
    crack = cracks(paths, 1.0 * FINE)
    height = soft * 0.0011 + trowel * 0.0005 + grain * 0.00014 - bubbles * 0.0030 - crack * 0.0022
    color = np.array([0.54, 0.535, 0.515]) * (1 + 0.055 * soft + 0.06 * trowel + 0.045 * grain)[..., None]
    pale = step(0.1, 1.5, waves(105, 3, 40, 0.9, (1.6, 1.0)))
    color = mix(color, (0.66, 0.65, 0.62), pale * 0.35)
    damp = step(0.2, 1.4, waves(106, 2, 20, 0.9))
    color = mix(color, (0.37, 0.36, 0.34), damp * 0.40)
    color = mix(color, (0.24, 0.23, 0.22), bubbles * 0.55 + crack * 0.7)
    save("concrete", metres, height, color, 0.86 + 0.05 * grain - 0.09 * damp + 0.04 * pale, 0.9, even=0.75)


def plaster():
    metres = 2.0
    hand = moved(waves(110, 3, 26, 0.7), 40 * FINE * waves(111, 2, 8, 0.8), 40 * FINE * waves(112, 2, 8, 0.8))
    sand = waves(113, 90, 500, -0.1)
    # Thin strokes of the float.
    float_ = waves(114, 8, 160, 0.5, (0.6, 4.0)) * step(-0.3, 0.8, hand)
    r, paths = rng("plaster cracks"), []
    for _ in range(5):
        paths += torn(r, *r.uniform(0, N, 2), r.uniform(0, 6.3), N * r.uniform(0.12, 0.4), 2)
    crack = cracks(paths, 0.8 * FINE)
    # Where it has come off, the coarse coat below shows.
    gone = waves(117, 2, 40, 1.5) + 0.03 * waves(108, 20, 90, 0.4)
    off = step(1.12, 1.15, gone)
    height = (hand * 0.0016 + float_ * 0.0006 + sand * 0.00030 - crack * 0.0016) * (1 - off) \
        + (-0.0050 + sand * 0.0009 + waves(118, 20, 120, 0.5) * 0.0012) * off
    color = np.array([0.73, 0.68, 0.58]) * (1 + 0.035 * hand + 0.04 * float_ + 0.03 * sand)[..., None]
    old = step(-0.2, 1.4, waves(119, 2, 24, 0.9))
    color = mix(color, (0.60, 0.53, 0.42), old * 0.42)
    color = mix(color, (0.80, 0.76, 0.68), step(0.95, 1.12, gone) * 0.4)
    below = np.array([0.49, 0.44, 0.37]) * (1 + 0.14 * sand)[..., None]
    color = mix(color, (0.34, 0.29, 0.23), crack * 0.6)
    color = color * (1 - off[..., None]) + below * off[..., None]
    save("plaster", metres, height, color, 0.90 + 0.05 * sand + 0.04 * off, 0.9)


def bark():
    metres = 1.0
    bend = waves(120, 2, 16, 0.9, (1.0, 0.7))
    _, gap, plate = cells(121, 13, 4)
    gap, plate_ = moved(gap, 30 * FINE * bend, 14 * FINE * waves(122, 2, 14, 0.8)), plate
    ridge = 1 - abs(waves(123, 7, 60, 0.75, (1.0, 4.2)))
    ridge = moved(ridge, 22 * FINE * bend, 0 * bend)
    deep = step(0.0, 0.42, gap)
    fibre = waves(124, 30, 420, 0.3, (1.0, 7.0))
    # Short tears across the plates.
    r, paths = rng("bark tears"), []
    for _ in range(150):
        paths += torn(r, *r.uniform(0, N, 2), r.normal(0, 0.12) + np.pi * r.integers(0, 2), r.uniform(0.015, 0.05) * N, 0)
    across = cracks(paths, 1.5 * FINE) * deep
    height = deep * 0.016 + np.clip(ridge, 0, 1) * 0.010 * (0.3 + 0.7 * deep) + fibre * 0.0011 - across * 0.0025
    high = np.clip(height / 0.026, 0, 1)
    color = paint((0, (0.13, 0.10, 0.08)), (0.35, (0.25, 0.19, 0.15)), (0.7, (0.40, 0.33, 0.27)), (1, (0.52, 0.45, 0.38)))(high)
    color = color * (1 + 0.13 * fibre + 0.10 * waves(126, 2, 20, 0.8))[..., None]
    lichen = step(0.95, 1.25, waves(127, 10, 90, 0.5) + 0.5 * waves(128, 1, 6, 0.7)) * step(0.4, 0.7, high)
    color = mix(color, (0.50, 0.54, 0.42), lichen * 0.65)
    save("bark", metres, height, color, 0.94 + 0.04 * fibre, 0.55, 0.9, even=0.75)


def metal():
    """Paint that has come off, and rust that runs out from under it."""
    metres = 1.4
    where = waves(130, 2, 90, 0.85)
    peel = where + 0.10 * waves(131, 60, 400, 0.2)
    gone = step(0.62, 0.66, peel)
    lifted = step(0.46, 0.62, peel) * (1 - gone)
    bare = step(1.05, 1.25, peel)
    grain, spots = waves(132, 70, 500, 0.0), step(1.05, 1.35, waves(133, 40, 300, 0.2))
    rust = waves(134, 12, 200, 0.6)
    scratch = np.zeros((N, N))
    r = rng("scratches")
    y, x = np.mgrid[0:N, 0:N]
    for _ in range(46):
        cx, cy, turn, long, wide = r.uniform(0, N), r.uniform(0, N), r.normal(0, 0.5), r.uniform(20, 130) * FINE, r.uniform(0.4, 1.1) * FINE
        dx, dy = (x - cx + N / 2) % N - N / 2, (y - cy + N / 2) % N - N / 2
        a, b = dx * np.cos(turn) + dy * np.sin(turn), dy * np.cos(turn) - dx * np.sin(turn)
        scratch = np.maximum(scratch, step(wide + 0.7, wide - 0.3, abs(b + 0.0007 / FINE * a * a)) * step(long, long * 0.6, abs(a)))
    orange_peel = waves(135, 50, 160, 0.2)
    height = (0.00034 + 0.00022 * lifted + orange_peel * 0.00002) * (1 - gone) + (rust * 0.00018 + grain * 0.00008) * gone * (1 - bare) \
        - bare * 0.0001 - scratch * 0.00012 * (1 - gone) + spots * 0.00016 * (1 - gone)
    # The paint is grey here, so that a material can give it any colour.
    color = np.array([0.72, 0.72, 0.72]) * (1 + 0.04 * waves(136, 2, 20, 0.9) + 0.02 * orange_peel)[..., None]
    color = mix(color, (0.82, 0.82, 0.82), scratch * 0.6)
    run = step(0.0, 1.3, blur(np.roll(gone, 26 * FINE, 0), 14 * FINE) * 2.2 + 0.3 * waves(137, 6, 90, 0.6, (1.0, 7.0)) - 0.2)
    ochre = paint((0, (0.20, 0.10, 0.07)), (0.45, (0.38, 0.19, 0.10)), (0.8, (0.52, 0.28, 0.13)), (1, (0.60, 0.38, 0.20)))(
        np.clip(0.45 + 0.32 * rust + 0.12 * grain, 0, 1))
    worn = np.array([0.42, 0.38, 0.35]) * (1 + 0.15 * grain)[..., None]
    rusty = np.clip(gone + spots * 0.8, 0, 1)
    color = mix(color, ochre * 1.15, run * 0.45 * (1 - rusty))
    color = color * (1 - rusty[..., None]) + mix(ochre, worn, bare * 0.6) * rusty[..., None]
    rough = (0.42 + 0.05 * orange_peel + 0.22 * run + 0.15 * scratch) * (1 - rusty) + (0.90 - 0.28 * bare + 0.05 * grain) * rusty
    # Height says where there is paint: half and more.
    paint_on = 1 - rusty
    save("metal", metres, height, color, rough, 0.7)
    data = np.asarray(Image.open(HERE / "metal_data.jpg")).copy()
    data[..., 2] = np.clip(255 * small(0.08 + 0.84 * paint_on + 0.06 * rust)[..., 0], 0, 255)
    Image.fromarray(data).save(HERE / "metal_data.jpg", quality=88, subsampling=0, optimize=True)


ALL = (stones, paving, concrete, plaster, bricks, planks, bark, soil, moss, metal, roof, gravel)

if __name__ == "__main__":
    for make in ALL:
        if len(sys.argv) < 2 or make.__name__ in sys.argv[1:]:
            make()
