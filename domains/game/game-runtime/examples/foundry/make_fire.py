#!/usr/bin/env python3
"""Writes textures/roar.png: a wide fire on a bed of coal, 8 by 8 images that go round in a circle.

It uses the small simulation of hot gas that made the pictures of the ready-made effects, with a bed as
wide as a mouth of the furnace. Takes about a minute.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parents[4] / "platform/vfx/examples"))

import make_pictures as gas  # noqa: E402
from make_pictures import SIDE, X, Y, Gas, glow, noise, smooth, srgb  # noqa: E402

GRID, CELL = 8, SIDE


def fire():
    """Many tongues beside each other. Its colours are light."""
    warm, images, blend = 70, GRID * GRID, 16
    layers = []
    for seed in (11, 17, 29):
        nothing = np.zeros((SIDE, SIDE))
        dice = np.random.default_rng(seed + 50)
        layers.append((Gas(seed, nothing, nothing, 0.1), noise(dice, 9, 3), noise(dice, 7, 2)))
    seen = []
    for frame in range(warm + images + blend):
        total = np.zeros((SIDE, SIDE))
        for one, uneven, puff in layers:
            for part in range(4):
                time = frame + part / 4
                fuel = np.clip(0.80 + 0.45 * uneven[int(time * 1.9) % SIDE] + 0.2 * puff[int(time * 3.1) % SIDE], 0, 1.6)
                bed = smooth(1, 0.25, np.abs(X - 0.5) / 0.36) * smooth(1, 0.3, np.abs(Y - 0.10) / 0.06)
                one.heat = np.maximum(one.heat, bed * fuel)
                one.step(0.005, 10.0, 0.5, 0, 0.07, 1.0)
                # Thin parts go out first, so tongues come to a point. The sides burn lower than the middle.
                aside = np.abs(X - 0.5) * 2
                one.heat = np.maximum(one.heat - 0.0095 - 0.010 * Y - 0.012 * aside**3, 0)
            total = np.maximum(total, one.heat) * 0.6 + (total + one.heat) * 0.2
        if frame >= warm:
            seen.append(total)
    for index in range(images):
        heat = seen[index]
        if index < blend:
            share = index / blend
            heat = heat * share + seen[images + index] * (1 - share)
        ground = 0.05 + 0.7 * (X - 0.5) ** 2
        cover = gas.faded(smooth(0.03, 0.46, heat) * smooth(ground, ground + 0.17, Y))[..., None]
        # The particle has the orange, so that the light around the fire has it, too.
        color = np.minimum(glow(heat * 1.25) / (1, 0.55, 0.25), 1)
        yield color * cover, cover * 0.7


def main():
    side = CELL * GRID
    out = np.zeros((side, side, 4))
    for index, (color, alpha) in enumerate(fire()):
        row, column = divmod(index, GRID)
        image = np.concatenate([srgb(color), np.clip(alpha, 0, 1)], -1)[::-1]
        out[row * CELL : (row + 1) * CELL, column * CELL : (column + 1) * CELL] = image
    Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA").save(HERE / "textures/roar.png", optimize=True)


if __name__ == "__main__":
    main()
