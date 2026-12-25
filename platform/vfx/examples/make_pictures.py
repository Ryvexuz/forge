#!/usr/bin/env python3
"""Writes the pictures of the ready-made effects to effects/. Needs numpy and Pillow.

Each is a sheet of 8 by 8 images, for one life of a particle or, for the flame, in a circle. They come from a small
simulation of hot gas in this file and from nothing else, so they are free to use.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image

SIDE = 256  # cells of the simulation along each side
CELL = 128  # pixels of one image
GRID = 8

axis = (np.arange(SIDE) + 0.5) / SIDE
X, Y = np.meshgrid(axis, axis)  # Y goes up
FX, FY = np.meshgrid(np.fft.rfftfreq(SIDE), np.fft.fftfreq(SIDE))
FAR = np.maximum(FX * FX + FY * FY, 1e-12)
# The finest waves have no direction on a grid, and near its sides everything comes to rest.
CLEAR = (np.abs(FX) < 0.5) & (np.abs(FY) < 0.5)
CALM = np.clip(np.minimum.reduce([X, 1 - X, Y, 1 - Y]) / 0.05, 0, 1)
ROWS, COLUMNS = np.meshgrid(np.arange(SIDE), np.arange(SIDE), indexing="ij")


def noise(rng, scale, octaves=4):
    """Smooth noise around 0 with details down to 1 / (scale * 2 ** octaves)."""
    out = np.zeros((SIDE, SIDE))
    far = np.sqrt(FAR) * SIDE
    for octave in range(octaves):
        width = scale * 2**octave
        band = np.exp(-(((far - width) / (0.4 * width)) ** 2))
        part = np.fft.irfft2(np.fft.rfft2(rng.standard_normal((SIDE, SIDE))) * band, (SIDE, SIDE))
        out += part / (part.std() + 1e-9) / 1.7**octave
    return out / out.std()


def moved(field, u, v, t):
    """The field after the flow has carried it for `t`."""
    x = np.clip(COLUMNS - u * t * SIDE, 0, SIDE - 1.001)
    y = np.clip(ROWS - v * t * SIDE, 0, SIDE - 1.001)
    x0, y0 = x.astype(int), y.astype(int)
    fx, fy = x - x0, y - y0
    low = field[y0, x0] * (1 - fx) + field[y0, x0 + 1] * fx
    high = field[y0 + 1, x0] * (1 - fx) + field[y0 + 1, x0 + 1] * fx
    return low * (1 - fy) + high * fy


def sharp(field, u, v, t):
    """Like `moved`, but keeps details (MacCormack's way)."""
    there = moved(field, u, v, t)
    back = moved(there, u, v, -t)
    better = there + 0.5 * (field - back)
    near = [np.roll(there, by, axis) for by in (-1, 1) for axis in (0, 1)] + [there]
    return np.clip(better, np.min(near, axis=0), np.max(near, axis=0))


def whole(u, v):
    """The nearest flow that neither gains nor loses gas."""
    a, b = np.fft.rfft2(u) * CLEAR, np.fft.rfft2(v) * CLEAR
    along = (FX * a + FY * b) / FAR
    return np.fft.irfft2(a - FX * along, u.shape), np.fft.irfft2(b - FY * along, v.shape)


def curls(u, v, strength):
    """Gives small whirls back what the grid takes from them."""
    spin = np.gradient(v, axis=1) - np.gradient(u, axis=0)
    gy, gx = np.gradient(np.abs(spin))
    length = np.hypot(gx, gy) + 1e-6
    return strength * gy / length * spin, -strength * gx / length * spin


class Gas:
    def __init__(self, seed, heat, soot, swirl, spread=0.0, centre=(0.5, 0.5)):
        rng = np.random.default_rng(seed)
        self.rng = rng
        self.heat, self.soot = heat, soot
        flow = noise(rng, 5, 4) * swirl / SIDE * 6
        self.v, self.u = np.gradient(flow * SIDE)
        self.u, self.v = -self.v, self.u
        self.push = (X - centre[0], Y - centre[1], spread)

    def step(self, t, lift, cool, thin, whirl, drag):
        px, py, spread = self.push
        cu, cv = curls(self.u, self.v, whirl)
        self.u += t * cu * SIDE
        self.v += t * (cv * SIDE + lift * self.heat)
        self.u, self.v = whole(self.u * CALM, self.v * CALM)
        # Hot gas that grows pushes everything away from the middle.
        grow = spread * np.minimum(self.heat, 1)
        u, v = self.u + px * grow, self.v + py * grow
        slow = np.exp(-drag * t)
        self.u, self.v = moved(self.u, u, v, t) * slow, moved(self.v, u, v, t) * slow
        self.heat = sharp(self.heat, u, v, t) * np.exp(-cool * t)
        self.soot = sharp(self.soot, u, v, t) * np.exp(-thin * t)


def faded(image):
    """Nothing may touch the side of an image, or its neighbours would show."""
    side = np.minimum.reduce([X, 1 - X, Y, 1 - Y])
    edge = np.clip(side / 0.06, 0, 1)
    return image * (edge * edge * (3 - 2 * edge))


def small(field):
    by = SIDE // CELL
    return field.reshape(CELL, by, CELL, by, -1).mean((1, 3))


def near(field):
    """The part of the simulation where the flame is, as one image."""
    left, low, side = 48, 16, 160
    out = []
    for channel in range(field.shape[-1]):
        part = Image.fromarray(field[low : low + side, left : left + side, channel].astype("f"))
        out.append(np.asarray(part.resize((CELL, CELL), Image.LANCZOS)))
    fade = small(faded(np.ones((SIDE, SIDE))))
    return np.clip(np.stack(out, -1), 0, None) * (fade if len(out) == 1 else 1)


def glow(heat):
    """The colour of hot soot, from deep red to nearly white, linear."""
    h = np.clip(heat, 0, 1.4)[..., None]
    knots = [0, 0.25, 0.5, 0.8, 1.1, 1.4]
    colors = np.array([[1, 0.05, 0], [1, 0.12, 0.01], [1, 0.3, 0.04], [1, 0.55, 0.13],
                       [1, 0.76, 0.32], [1, 0.9, 0.6]])
    return np.concatenate([np.interp(h, knots, colors[:, i]) for i in range(3)], -1)


def srgb(linear):
    linear = np.clip(linear, 0, 1)
    return np.where(linear <= 0.0031308, 12.92 * linear, 1.055 * linear ** (1 / 2.4) - 0.055)


def smooth(low, high, x):
    x = np.clip((x - low) / (high - low), 0, 1)
    return x * x * (3 - 2 * x)


def flame():
    """A fire that burns on and on: the last image leads to the first. Its colours are light."""
    warm, images, blend = 60, GRID * GRID, 14
    layers = []
    for seed in (3, 8):
        nothing = np.zeros((SIDE, SIDE))
        gas = Gas(seed, nothing, nothing, 0.1)
        # What burns comes up unevenly, in a long strip of noise that passes by.
        layers.append((gas, noise(np.random.default_rng(seed + 50), 5, 3)))
    seen = []
    for frame in range(warm + images + blend):
        total = np.zeros((SIDE, SIDE))
        for gas, uneven in layers:
            for part in range(4):
                time = frame + part / 4
                row = uneven[int(time * 1.7) % SIDE]
                fuel = np.clip(0.95 + 0.4 * row, 0, 1.5)
                bed = smooth(1, 0.3, np.hypot((X - 0.5) / 0.19, (Y - 0.1) / 0.085))
                gas.heat = np.maximum(gas.heat, bed * fuel)
                gas.step(0.005, 9.0, 0.5, 0, 0.05, 1.0)
                # Hot gas gives off as much whether there is much or little of it, so thin parts
                # go out first and tongues come to a point.
                gas.heat = np.maximum(gas.heat - 0.0105 - 0.011 * Y, 0)
            total += gas.heat / len(layers)
        if frame >= warm:
            seen.append(total)
    for index in range(images):
        heat = seen[index]
        if index < blend:
            share = index / blend
            heat = heat * share + seen[images + index] * (1 - share)
        # Out of nothing at the bottom, for there is wood or a torch.
        ground = 0.06 + 5 * (X - 0.5) ** 2
        alpha = smooth(0.02, 0.42, heat) * smooth(ground, ground + 0.1, Y)
        cover = near(alpha[..., None])
        # Fire hides part of what is behind it, or it would be pale by day.
        # The particle has the orange, so that the light around the fire has it, too.
        color = np.minimum(glow(heat * 1.4) / (1, 0.55, 0.25), 1)
        yield near(color) * cover, cover * 0.8


def smoke():
    """A puff that swells, curls and thins out, lit from above."""
    layers = []
    for seed in (1, 2, 5):
        rng = np.random.default_rng(seed)
        lumps = noise(rng, 4) * 0.16
        ball = smooth(1.15, 0.2, np.hypot(X - 0.5, Y - 0.45) / 0.23 + lumps)
        layers.append(Gas(seed, ball.copy(), ball, 0.4, 1.3, (0.5, 0.45)))
    for frame in range(GRID * GRID):
        total = np.zeros((SIDE, SIDE))
        for gas in layers:
            for _ in range(2):
                gas.step(0.011, 0.8, 1.0, 0.2, 0.04, 1.0)
            total += gas.soot / len(layers)
        # How much of it is between a point and the light above.
        above = np.cumsum(total[::-1], 0)[::-1] / SIDE
        aside = np.cumsum(total, 1) / SIDE
        light = 0.35 + 0.65 * np.exp(-6 * above - 2.5 * aside)
        alpha = (1 - np.exp(-2.6 * total)) * (1 - 0.75 * smooth(24, 63, frame))
        grey = np.repeat(light[..., None], 3, -1)
        yield small(grey), small(faded(alpha))


def blast():
    """A ball of fire that turns into black smoke. Its colours are light, too."""
    layers = []
    for seed in (4, 7, 9):
        rng = np.random.default_rng(seed)
        lumps = noise(rng, 5) * 0.17
        ball = smooth(1.1, 0.3, np.hypot(X - 0.5, Y - 0.47) / 0.16 + lumps)
        layers.append(Gas(seed, ball * 1.6, ball.copy(), 0.9, 9.0, (0.5, 0.47)))
    for frame in range(GRID * GRID):
        heat, soot = np.zeros((SIDE, SIDE)), np.zeros((SIDE, SIDE))
        for gas in layers:
            for _ in range(2):
                gas.step(0.007, 1.3, 2.3, 0.4, 0.09, 1.8)
            gas.push = (gas.push[0], gas.push[1], gas.push[2] * 0.9)
            heat += gas.heat / len(layers)
            soot += gas.soot / len(layers)
        above = np.cumsum(soot[::-1], 0)[::-1] / SIDE
        end = 1 - smooth(34, 63, frame)
        alpha = faded((1 - np.exp(-4.5 * soot)) * end)
        fire = glow(heat * 1.1) * (smooth(0.1, 0.9, heat) ** 1.5)[..., None]
        grey = (0.012 * np.exp(-5 * above))[..., None]
        yield small((fire + grey) * alpha[..., None]), small(alpha)


def sheet(images):
    side = CELL * GRID
    out = np.zeros((side, side, 4))
    for index, (color, alpha) in enumerate(images):
        row, column = divmod(index, GRID)
        image = np.concatenate([srgb(color), np.clip(alpha, 0, 1)], -1)[::-1]
        out[row * CELL : (row + 1) * CELL, column * CELL : (column + 1) * CELL] = image
    return Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA")


def main():
    folder = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent / "effects"
    for make in (flame, smoke, blast):
        sheet(make()).save(folder / f"{make.__name__}.png", optimize=True)


if __name__ == "__main__":
    main()
