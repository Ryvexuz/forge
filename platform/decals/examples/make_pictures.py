#!/usr/bin/env python3
"""Writes the pictures of the ready-made decals to decals/. Needs numpy and Pillow.

Each kind has its colours, with how much of the surface it covers in alpha, and most have normals that come from
heights. All of it is drawn by this file and by nothing else, so the pictures are free to use.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image

SIDE = 512  # what the renderer keeps
FINE = 2  # drawn larger by this and made smaller


def grid(side):
    axis = (np.arange(side) + 0.5) / side
    return np.meshgrid(axis, axis)  # Y goes down, as in a picture


def noise(seed, side, scale, octaves=5, fall=1.8):
    """Smooth noise around 0 that goes on past the edges, with a deviation of 1."""
    rng = np.random.default_rng(seed)
    fx, fy = np.meshgrid(np.fft.rfftfreq(side, 1 / side), np.fft.fftfreq(side, 1 / side))
    far = np.hypot(fx, fy)
    out = np.zeros((side, side))
    for octave in range(octaves):
        width = scale * 2**octave
        band = np.exp(-(((far - width) / (0.45 * width)) ** 2))
        part = np.fft.irfft2(np.fft.rfft2(rng.standard_normal((side, side))) * band, (side, side))
        out += part / (part.std() + 1e-9) / fall**octave
    return out / out.std()


def smooth(low, high, x):
    """From 0 at `low` to 1 at `high`, which may be the smaller one."""
    x = np.clip((x - low) / (high - low), 0, 1)
    return x * x * (3 - 2 * x)


def srgb(linear):
    linear = np.clip(linear, 0, 1)
    return np.where(linear <= 0.0031308, 12.92 * linear, 1.055 * linear ** (1 / 2.4) - 0.055)


def small(field, by=FINE):
    side = field.shape[0] // by
    return field.reshape(side, by, side, by, -1).mean((1, 3))


def colors(shade, alpha):
    """`shade` is linear: a number for each point, or three."""
    shade = shade if shade.ndim == 3 else np.repeat(shade[..., None], 3, -1)
    alpha = np.clip(alpha, 0, 1)[..., None]
    # The mean of what is seen, and not of what is hidden.
    cover = small(alpha)
    color = small(shade * (alpha + 1e-4)) / small(alpha + 1e-4)
    return np.concatenate([srgb(color), cover], -1)


def normals(height, metres):
    """From heights in metres on a square that is `metres` wide. Green points up in the picture."""
    step = metres / height.shape[0]
    down = (np.roll(height, -1, 0) - np.roll(height, 1, 0)) / (2 * step)
    right = (np.roll(height, -1, 1) - np.roll(height, 1, 1)) / (2 * step)
    normal = np.stack([-right, down, np.ones_like(height)], -1)
    normal = small(normal / np.linalg.norm(normal, axis=-1, keepdims=True))
    normal /= np.linalg.norm(normal, axis=-1, keepdims=True)
    return normal * 0.5 + 0.5


def sheet(parts):
    """Four pictures in one file."""
    return np.concatenate([np.concatenate(parts[:2], 1), np.concatenate(parts[2:], 1)], 0)


def ray_noise(seed, angle, count):
    """A value for each direction, the same after a whole turn."""
    values = np.random.default_rng(seed).uniform(-1, 1, count)
    at = (angle / (2 * np.pi) % 1) * count
    low = np.floor(at).astype(int) % count
    part = at - np.floor(at)
    part = part * part * (3 - 2 * part)
    return values[low] * (1 - part) + values[(low + 1) % count] * part


def bullet_hole():
    """Chipped plaster around a dark hole, in four versions, each 12 centimetres wide."""
    side = SIDE // 2 * FINE
    x, y = grid(side)
    x, y = x - 0.5, y - 0.5
    shades, reliefs = [], []
    for seed in range(4):
        far, angle = np.hypot(x, y), np.arctan2(y, x)
        rough = noise(seed + 20, side, 6)
        hole = 0.052 + 0.006 * ray_noise(seed, angle, 9) + 0.002 * rough
        chip = 0.17 + 0.075 * ray_noise(seed + 40, angle, 7) + 0.03 * ray_noise(seed + 60, angle, 23)
        chip = chip + 0.006 * rough
        inside = smooth(chip, chip - 0.012, far)
        through = smooth(hole, hole - 0.012, far)
        # The bowl has steps where flakes broke off.
        deep = np.clip((chip - far) / (chip - hole), 0, 1)
        steps = np.floor(deep * 3 + 0.35 * rough) / 3
        height = -(0.35 * deep + 0.65 * np.clip(steps, 0, 1)) * inside * 0.006
        height += noise(seed + 80, side, 30, 3) * 0.00025 * inside
        height -= through * 0.02
        # Cracks run out from it.
        crack = np.zeros_like(far)
        rng = np.random.default_rng(seed + 100)
        for _ in range(5):
            way = rng.uniform(-np.pi, np.pi)
            along = x * np.cos(way) + y * np.sin(way)
            aside = -x * np.sin(way) + y * np.cos(way)
            wander = 0.02 * np.interp(along, np.linspace(0, 0.5, 9), rng.normal(0, 1, 9))
            length = rng.uniform(0.28, 0.42)
            width = np.maximum(0.005 * (1 - along / length), 1e-6)
            crack = np.maximum(crack, smooth(width, width * 0.3, np.abs(aside - wander)) * (along > 0) * (width > 0.0004))
        dust = np.exp(-((far / 0.24) ** 2)) * (0.45 + 0.2 * rough)
        shade = 0.42 + 0.05 * noise(seed + 120, side, 24, 3)
        shade = shade * (1 - 0.35 * deep * inside)
        shade = shade * (1 - 0.93 * through)
        shade = shade * (1 - 0.8 * crack * (1 - inside))
        soot = np.exp(-((far / 0.1) ** 2)) * (1 - through) * 0.5
        shade = shade * (1 - soot)
        alpha = np.maximum.reduce([inside, crack * 0.85, np.clip(dust, 0, 0.5) * smooth(0.48, 0.3, far)])
        shades.append(colors(shade, alpha))
        reliefs.append(normals(height - crack * 0.0012 * (1 - inside), 0.12))
    return {"bullet_hole.png": sheet(shades), "bullet_hole_normal.png": sheet(reliefs)}


def scorch():
    """Soot of an explosion, thrown outwards from the middle."""
    side = SIDE * FINE
    x, y = grid(side)
    x, y = x - 0.5, y - 0.5
    far, angle = np.hypot(x, y), np.arctan2(y, x)
    lumps = noise(1, side, 5)
    rays = 0.6 * ray_noise(2, angle, 41) + 0.4 * ray_noise(3, angle, 97)
    reach = 0.27 + 0.03 * lumps + 0.09 * rays * smooth(0.05, 0.3, far)
    alpha = smooth(1.5, 0.35, far / reach) * (0.93 + 0.05 * noise(4, side, 40, 3))
    # Specks that flew further than the rest.
    specks = smooth(2.3, 3.0, noise(5, side, 60, 3)) * smooth(0.49, 0.2, far)
    alpha = np.maximum(alpha, 0.7 * specks) * smooth(0.5, 0.44, far)
    ash = smooth(0.16, 0.0, far + 0.02 * lumps) * smooth(-0.4, 1.2, noise(6, side, 18, 4))
    shade = np.stack([0.013 + 0.10 * ash, 0.012 + 0.095 * ash, 0.011 + 0.088 * ash], -1)
    return {"scorch.png": colors(shade, alpha)}


def tyre_track():
    """Rubber that a tyre left on a road. The picture goes on at its top and bottom."""
    side = SIDE * FINE
    x, y = grid(side)
    away = np.abs(x - 0.5) * 2
    cover = smooth(0.98, 0.86, away)
    # Three grooves along the way, and slanted ones across the shoulders.
    for middle in (0.0, 0.42):
        cover = cover * smooth(0.022, 0.04, np.abs(away - middle))
    slant = (y * 14 + away * 1.6) % 1
    lug = smooth(0.0, 0.05, slant) * smooth(0.26, 0.2, slant)
    cover = cover * (1 - lug * smooth(0.44, 0.5, away))
    fine = (y * 28 - away * 2.5) % 1
    sipe = smooth(0.0, 0.05, fine) * smooth(0.16, 0.11, fine)
    cover = cover * (1 - 0.7 * sipe * smooth(0.42, 0.38, away) * smooth(0.04, 0.08, away))
    # Rubber stays on the high grains of the road, and more of it at the shoulders.
    grain = noise(1, side, 70, 3)
    uneven = noise(2, side, 4, 3)
    held = smooth(-1.0, 0.6, grain + 0.35 * uneven + 0.8 * (away - 0.4))
    shade = np.full_like(x, 0.012) + 0.006 * np.clip(grain, 0, 2)
    return {"tyre_track.png": colors(shade, cover * (0.25 + 0.65 * held))}


def boot(x, y):
    """How far inside the sole a point is, in metres, for a right boot whose toe points up. The sole is 30 cm long."""
    # Circles along the middle line of a foot: place, and half of the width.
    line = [(0.004, 0.125, 0.032), (0.006, 0.09, 0.043), (0.004, 0.05, 0.049), (-0.002, 0.0, 0.042),
            (-0.004, -0.04, 0.035), (0.0, -0.085, 0.036), (0.0, -0.112, 0.035)]
    inside = np.full_like(x, -1.0)
    for (ax, ay, ar), (bx, by, br) in zip(line, line[1:]):
        dx, dy = bx - ax, by - ay
        part = np.clip(((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy), 0, 1)
        inside = np.maximum(inside, ar + (br - ar) * part - np.hypot(x - ax - dx * part, y - ay - dy * part))
    return inside


def boot_print():
    """A boot in soft ground, pressed in deeper where its sole has lugs."""
    side = SIDE * FINE
    x, y = grid(side)
    x, y = (x - 0.5) * 0.36, (0.5 - y) * 0.36
    grain = noise(1, side, 30, 4)
    inside = boot(x, y) + 0.0012 * noise(2, side, 14, 3)
    sole = smooth(-0.001, 0.004, inside)
    rim = np.exp(-(((inside + 0.007) / 0.006) ** 2))
    bar = np.abs(((y + 0.35 * np.abs(x)) / 0.019) % 1 - 0.5)
    lug = smooth(0.17, 0.23, bar) * smooth(0.007, 0.011, inside)
    edge = smooth(0.001, 0.004, inside) * smooth(0.0105, 0.0085, inside)
    arch = smooth(-0.052, -0.047, y) * smooth(-0.004, -0.009, y)
    tread = np.maximum(lug * (1 - arch), edge)
    height = -0.009 * sole - 0.007 * tread * sole + 0.004 * rim * (1 - sole) + 0.0004 * grain * smooth(-0.02, -0.005, inside)
    # Packed ground is darker, and what was pushed up is not.
    shade = np.stack([0.060 - 0.028 * tread, 0.045 - 0.021 * tread, 0.031 - 0.015 * tread], -1)
    shade = shade * (1 + 0.12 * grain[..., None])
    alpha = np.maximum(sole * (0.62 + 0.3 * tread), rim * (1 - sole) * 0.35)
    far = np.maximum(np.abs(x), np.abs(y)) / 0.18
    alpha = alpha * smooth(1.0, 0.9, far)
    return {"boot_print.png": colors(shade, alpha), "boot_print_normal.png": normals(height, 0.36)}


def walk(rng, start, way, length, width, out, bend=0.22, forks=0.045):
    """One crack as short straight parts, with others that leave it."""
    at = np.array(start, float)
    step = 0.012
    count = int(length / step)
    for number in range(count):
        rest = 1 - number / count
        way += rng.normal(0, bend)
        to = at + step * np.array([np.cos(way), np.sin(way)])
        out.append((*at, *to, width * (0.25 + 0.75 * rest)))
        if rng.random() < forks and rest > 0.25:
            turn = rng.choice([-1, 1]) * rng.uniform(0.5, 1.1)
            walk(rng, to, way + turn, length * rest * rng.uniform(0.4, 0.8), width * rest * 0.75, out, bend, forks)
        at = to


def cracks():
    """Cracks from one place, in four versions."""
    side = SIDE // 2 * FINE
    x, y = grid(side)
    shades, reliefs = [], []
    for seed in range(4):
        rng = np.random.default_rng(seed + 3)
        parts = []
        first = rng.uniform(0, 2 * np.pi)
        for arm in range(4):
            way = first + arm * np.pi / 2 + rng.normal(0, 0.3)
            walk(rng, (0.5, 0.5), way, rng.uniform(0.36, 0.46), 0.0062, parts)
        gap = np.full_like(x, -9.0)
        for ax, ay, bx, by, width in parts:
            # Only what is near.
            low = [max(int((min(a, b) - 0.03) * side), 0) for a, b in ((ax, bx), (ay, by))]
            high = [int((max(a, b) + 0.03) * side) + 1 for a, b in ((ax, bx), (ay, by))]
            box = (slice(low[1], high[1]), slice(low[0], high[0]))
            px, py = x[box] - ax, y[box] - ay
            dx, dy = bx - ax, by - ay
            part = np.clip((px * dx + py * dy) / (dx * dx + dy * dy + 1e-12), 0, 1)
            near = 1 - np.hypot(px - dx * part, py - dy * part) / width
            gap[box] = np.maximum(gap[box], near)
        rough = noise(seed + 30, side, 40, 3)
        gap = gap + 0.12 * rough
        open_ = smooth(0.0, 0.55, gap)
        worn = smooth(-1.6, 0.2, gap) * (1 - open_)
        shade = 0.02 + 0.16 * worn * (1 + 0.2 * rough)
        edge = smooth(0.5, 0.46, np.maximum(np.abs(x - 0.5), np.abs(y - 0.5)))
        shades.append(colors(shade, np.maximum(open_ * 0.96, worn * 0.4) * edge))
        reliefs.append(normals((-0.012 * open_ - 0.0015 * worn) * edge, 1.0))
    return {"cracks.png": sheet(shades), "cracks_normal.png": sheet(reliefs)}


def puddle():
    """Water that lies still and has a wet edge."""
    side = SIDE * FINE
    x, y = grid(side)
    x, y = x - 0.5, y - 0.5
    shape = 0.33 - np.hypot(x, y * 1.12) + 0.052 * noise(5, side, 2.2, 5, 2.4)
    shape = shape * smooth(0.5, 0.44, np.maximum(np.abs(x), np.abs(y))) - 0.1 * smooth(0.42, 0.5, np.maximum(np.abs(x), np.abs(y)))
    water = smooth(0.0, 0.012, shape)
    wet = smooth(-0.035, 0.004, shape)
    deep = smooth(0.0, 0.16, shape)
    shade = np.stack([0.030 - 0.012 * deep, 0.028 - 0.010 * deep, 0.025 - 0.008 * deep], -1)
    alpha = np.maximum(water * (0.62 + 0.25 * deep), wet * 0.5)
    # Green is how rough it is: water is smooth, and what is only wet is less so.
    rough = 0.45 - 0.41 * water
    surface = np.stack([np.ones_like(x), rough, np.zeros_like(x)], -1)
    flat = np.concatenate([np.full((SIDE, SIDE, 2), 0.5), np.ones((SIDE, SIDE, 1))], -1)
    return {"puddle.png": colors(shade, alpha), "puddle_surface.png": small(surface), "puddle_normal.png": flat}


def arrow():
    """A white arrow that was painted on a road and is worn."""
    side = SIDE * FINE
    x, y = grid(side)
    away, up = np.abs(x - 0.5), 1 - y
    shaft = np.minimum(0.055 - away, np.minimum(up - 0.05, 0.62 - up))
    slope = np.hypot(0.24, 0.36)
    head = np.minimum((0.24 * (0.95 - up) - 0.36 * away) / slope, up - 0.59)
    inside = np.maximum(shaft, head)
    grain = noise(3, side, 60, 4)
    patches = noise(4, side, 5, 5)
    paint = smooth(0.0, 0.004, inside + 0.0012 * grain)
    worn = smooth(-2.1, -0.9, patches + 0.75 * grain) * (0.85 + 0.15 * smooth(-1, 1, grain))
    dirt = 0.5 + 0.09 * noise(6, side, 8, 4) + 0.04 * grain
    shade = np.stack([dirt * 1.02, dirt, dirt * 0.93], -1)
    return {"arrow.png": colors(shade, paint * worn)}


def main():
    folder = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent / "decals"
    for make in (bullet_hole, scorch, tyre_track, boot_print, cracks, puddle, arrow):
        for name, picture in make().items():
            picture = (np.clip(picture, 0, 1) * 255 + 0.5).astype(np.uint8)
            Image.fromarray(picture).save(folder / name, optimize=True)


if __name__ == "__main__":
    main()
