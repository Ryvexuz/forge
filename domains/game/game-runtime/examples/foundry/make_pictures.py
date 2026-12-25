#!/usr/bin/env python3
"""Draws the title and the signs of the display to textures/. No font is used: letters are outlines."""

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFilter

from make_textures import noise, ramp

OUT = Path(__file__).parent / "textures"
BIG = 4

CREAM, EMBER, STEAM, RED = (246, 232, 208), (255, 155, 61), (84, 220, 236), (255, 92, 60)


def letter(draw, kind, x, w, h, t):
    """Stencil letters out of thick bars, `t` thick."""
    def box(a, b, c, d, cut=0):
        cut = min(cut, (c - a) / 2, (d - b) / 2)
        draw.polygon([(x + a + cut, b), (x + c - cut, b), (x + c, b + cut), (x + c, d - cut), (x + c - cut, d), (x + a + cut, d), (x + a, d - cut), (x + a, b + cut)], 255)
    gap = t * 0.17
    c = t * 0.35
    if kind == "F":
        box(0, 0, t, h)
        box(t + gap, 0, w, t)
        box(t + gap, h / 2 - t / 2, w * 0.86, h / 2 + t / 2)
    elif kind in "OU":
        k = t * 0.62
        outer = [(x + k, 0), (x + w - k, 0), (x + w, k), (x + w, h - k), (x + w - k, h), (x + k, h), (x, h - k), (x, k)]
        inner = [(x + t + k * 0.3, t), (x + w - t - k * 0.3, t), (x + w - t, t + k * 0.3), (x + w - t, h - t - k * 0.3),
                 (x + w - t - k * 0.3, h - t), (x + t + k * 0.3, h - t), (x + t, h - t - k * 0.3), (x + t, t + k * 0.3)]
        if kind == "U":
            outer = [(x, 0), (x + w, 0)] + outer[3:7]
            inner = [(x + t, 0), (x + w - t, 0)] + inner[3:7]
        draw.polygon(outer, 255)
        draw.polygon(inner, 0)
        # The bridges of the stencil.
        if kind == "O":
            draw.rectangle((x + w / 2 - gap / 2, 0, x + w / 2 + gap / 2, t), 0)
        draw.rectangle((x + w / 2 - gap / 2, h - t - 2, x + w / 2 + gap / 2, h), 0)
    elif kind == "N":
        draw.polygon([(x, 0), (x + t * 1.02, 0), (x + w - t, h * 0.60), (x + w - t, 0), (x + w, 0), (x + w, h),
                      (x + w - t * 1.02, h), (x + t, h * 0.40), (x + t, h), (x, h)], 255)
    elif kind == "D":
        box(0, 0, t, h)
        draw.polygon([(x + t + gap, 0), (x + w - t * 0.9, 0), (x + w, t * 0.9), (x + w, h - t * 0.9), (x + w - t * 0.9, h), (x + t + gap, h), (x + t + gap, h - t),
                      (x + w - t * 1.3, h - t), (x + w - t, h - t * 1.3), (x + w - t, t * 1.3), (x + w - t * 1.3, t), (x + t + gap, t)], 255)
    elif kind == "R":
        box(0, 0, t, h)
        draw.polygon([(x + t + gap, 0), (x + w - t * 0.7, 0), (x + w, t * 0.7), (x + w, h * 0.52 - t * 0.4), (x + w - t * 0.7, h * 0.52 + t * 0.3), (x + t + gap, h * 0.52 + t * 0.3), (x + t + gap, h * 0.52 - t * 0.6),
                      (x + w - t, h * 0.52 - t * 0.6), (x + w - t, t), (x + t + gap, t)], 255)
        draw.polygon([(x + t * 1.3, h * 0.52 + t * 0.52), (x + t * 2.35, h * 0.52 + t * 0.52), (x + w, h), (x + w - t * 1.1, h)], 255)
    elif kind == "Y":
        draw.polygon([(x, 0), (x + t * 1.05, 0), (x + w / 2 - gap / 2, h * 0.42), (x + w / 2 - gap / 2, h * 0.6)], 255)
        draw.polygon([(x + w, 0), (x + w - t * 1.05, 0), (x + w / 2 + gap / 2, h * 0.42), (x + w / 2 + gap / 2, h * 0.6)], 255)
        box(w / 2 - t / 2, h * 0.66, w / 2 + t / 2, h)


def logo():
    w, h, t, space = 250, 360, 70, 48
    pad = 90
    size = (pad * 2 + 7 * w + 6 * space, pad * 2 + h)
    mask = Image.new("L", size, 0)
    part = Image.new("L", (size[0], h + 1), 0)
    draw = ImageDraw.Draw(part)
    for k, kind in enumerate("FOUNDRY"):
        letter(draw, kind, pad + k * (w + space), w, h, t)
    mask.paste(part, (0, pad))
    full = np.asarray(mask, float) / 255
    y, x = np.mgrid[0:size[1], 0:size[0]]
    share = np.clip((y - pad) / h, 0, 1)
    # Iron that comes out of the fire: white hot below, dark above.
    grain = np.asarray(Image.fromarray((noise(1024, 1.2, 9) * 255).astype(np.uint8)).resize((size[0], size[0])), float)[:size[1]] / 255
    heat = np.clip(share * 1.25 - 0.22 + (grain - 0.5) * 0.55, 0, 1)
    stops = np.array([[112, 98, 96], [172, 70, 32], [255, 120, 30], [255, 205, 110], [255, 246, 214]], float)
    at = heat * 4
    low = np.clip(at.astype(int), 0, 3)
    color = stops[low] + (stops[low + 1] - stops[low]) * (at - low)[..., None]
    # Light from above on the edges.
    soft = np.asarray(mask.filter(ImageFilter.GaussianBlur(5)), float) / 255
    edge = np.roll(soft, 4, 0) - np.roll(soft, -4, 0)
    color = np.clip(color - edge[..., None] * 90 * (1 - heat[..., None] * 0.7), 0, 255)
    glow = np.asarray(mask.filter(ImageFilter.GaussianBlur(34)), float) / 255 * np.clip(share * 1.4, 0, 1)
    out = np.zeros((*full.shape, 4))
    behind = np.clip(glow * 0.85, 0, 1)
    out[..., :3] = color * full[..., None] + np.array([255, 96, 20]) * (1 - full[..., None])
    out[..., 3] = 255 * np.maximum(full, behind * (1 - full) * 0.8)
    Image.fromarray(np.clip(out, 0, 255).astype(np.uint8), "RGBA").resize((size[0] // 2, size[1] // 2), Image.LANCZOS).save(OUT / "logo.png", optimize=True)


class Sign:
    """A picture of 128 pixels, drawn four times as large. Places go from 0 to 100."""

    def __init__(self):
        self.image = Image.new("RGBA", (128 * BIG, 128 * BIG), (0, 0, 0, 0))
        self.draw = ImageDraw.Draw(self.image)
        self.unit = 128 * BIG / 100

    def at(self, points):
        return [(x * self.unit, y * self.unit) for x, y in points]

    def shape(self, points, color):
        self.draw.polygon(self.at(points), color)

    def disc(self, x, y, r, color):
        self.draw.ellipse(self.at([(x - r, y - r), (x + r, y + r)]), color)

    def line(self, points, wide, color):
        self.draw.line(self.at(points), color, int(wide * self.unit), joint="curve")
        for x, y in (points[0], points[-1]):
            self.disc(x, y, wide / 2, color)

    def save(self, name):
        """With a dark rim, so that it can be read on everything."""
        shadow = self.image.getchannel("A").filter(ImageFilter.MaxFilter(13)).filter(ImageFilter.GaussianBlur(4))
        out = Image.new("RGBA", self.image.size, (20, 12, 8, 0))
        out.putalpha(ImageChops.multiply(shadow, Image.new("L", shadow.size, 210)))
        out.alpha_composite(self.image)
        out.resize((128, 128), Image.LANCZOS).save(OUT / f"icon_{name}.png", optimize=True)


def gear_shape(x, y, r, teeth, inner=0.76):
    out = []
    for k in range(teeth):
        for share, far in ((-0.28, inner), (-0.17, 1), (0.17, 1), (0.28, inner)):
            a = math.tau * (k + share) / teeth
            out.append((x + r * far * math.cos(a), y + r * far * math.sin(a)))
    return out


def curve(*points, steps=14):
    """A round line through control points, four at a time."""
    out = []
    for k in range(0, len(points) - 3, 3):
        a, b, c, d = (np.array(p, float) for p in points[k:k + 4])
        for s in np.linspace(0, 1, steps):
            out.append(tuple(a * (1 - s) ** 3 + 3 * b * s * (1 - s) ** 2 + 3 * c * s * s * (1 - s) + d * s**3))
    return out


def signs():
    s = Sign()
    outer = curve((50, 8), (62, 18), (75, 20), (86, 20), (88, 55), (75, 80), (50, 94), (25, 80), (12, 55), (14, 20), (25, 20), (38, 18), (50, 8))
    s.shape(outer, (165, 133, 90))
    s.shape([(50 + (x - 50) * 0.78, 50 + (y - 50) * 0.78) for x, y in outer], (233, 213, 180))
    s.shape(gear_shape(50, 48, 20, 8), (120, 84, 50))
    s.disc(50, 48, 7, (233, 213, 180))
    s.save("shield")

    s = Sign()
    flame = curve((52, 4), (56, 28), (86, 38), (82, 66), (79, 86), (64, 95), (50, 95), (34, 95), (19, 85), (18, 66), (17, 50), (30, 44), (31, 28), (40, 34), (42, 40), (42, 46), (52, 36), (52, 20), (52, 4))
    s.shape(flame, (240, 96, 28))
    s.shape([(50 + (x - 50) * 0.60, 95 + (y - 95) * 0.62) for x, y in flame], (255, 196, 90))
    s.shape([(50 + (x - 50) * 0.30, 95 + (y - 95) * 0.34) for x, y in flame], (255, 246, 214))
    s.save("flame")

    s = Sign()
    heart = curve((50, 90), (20, 68), (6, 50), (8, 32), (10, 14), (36, 6), (50, 28), (64, 6), (90, 14), (92, 32), (94, 50), (80, 68), (50, 90))
    s.shape(heart, (42, 143, 128))
    s.shape([(50 + (x - 50) * 0.8, 46 + (y - 46) * 0.8) for x, y in heart], (123, 224, 192))
    s.line([(18, 48), (38, 48), (46, 32), (56, 64), (63, 48), (82, 48)], 6, (20, 60, 55))
    s.save("heart")

    s = Sign()
    s.shape(gear_shape(42, 44, 36, 9), (224, 160, 66))
    s.disc(42, 44, 19, (120, 78, 30))
    s.disc(42, 44, 10, (246, 214, 140))
    s.shape(gear_shape(72, 74, 22, 8), (170, 182, 190))
    s.disc(72, 74, 8, (70, 80, 88))
    s.save("scrap")

    s = Sign()
    for k, (x, y) in enumerate(((30, 72), (58, 44))):
        turned = [(x + (a - b) * 0.72, y - (a + b) * 0.72) for a, b in ((-24, -6), (4, -6), (4, -13), (14, -9), (14, 9), (4, 13), (4, 6), (-24, 6))]
        s.shape(turned, (208, 214, 220) if k else (150, 158, 166))
    for a, b in (((78, 30), (92, 16)), ((70, 20), (74, 6)), ((82, 40), (96, 38))):
        s.line([a, b], 5, EMBER)
    s.save("rivet")

    s = Sign()
    drop = curve((50, 6), (56, 26), (82, 46), (82, 66), (82, 84), (68, 94), (50, 94), (32, 94), (18, 84), (18, 66), (18, 46), (44, 26), (50, 6))
    s.shape(drop, (47, 111, 190))
    s.shape([(50 + (x - 50) * 0.78, 60 + (y - 60) * 0.78) for x, y in drop], (110, 196, 245))
    s.line(curve((33, 62), (33, 76), (42, 83), (50, 84)), 6, (230, 248, 255))
    s.save("drop")

    s = Sign()
    s.shape([(30, 8), (62, 8), (62, 50), (88, 62), (92, 78), (92, 82), (26, 82), (26, 40)], (164, 92, 44))
    s.shape([(24, 82), (94, 82), (94, 92), (24, 92)], (50, 38, 34))
    s.shape([(28, 8), (64, 8), (64, 20), (28, 20)], (214, 150, 92))
    for y in (30, 40, 50):
        s.line([(48, y), (64, y + 3)], 4, CREAM)
    for y, w in ((36, 14), (54, 18), (70, 12)):
        s.line([(4, y), (4 + w, y)], 5, STEAM)
    s.save("boot")

    s = Sign()
    dice = np.random.default_rng(3)
    for row in range(4):
        for k in range(-1, 3):
            x0 = 8 + k * 30 + (15 if row % 2 else 0)
            a, b = max(8, x0), min(92, x0 + 27)
            if b - a > 6 and not (row == 0 and k == 2):
                f = dice.uniform(0.8, 1.15)
                s.shape([(a, 16 + row * 19), (b, 16 + row * 19), (b, 31 + row * 19), (a, 31 + row * 19)], tuple(int(min(255, c * f)) for c in (190, 88, 54)))
    s.save("brick")

    s = Sign()
    s.shape([(20, 92), (80, 92), (70, 64), (30, 64)], (38, 110, 118))
    s.shape([(24, 36), (62, 36), (66, 66), (24, 66)], (84, 190, 204))
    for y in (40, 54):
        s.line([(60, y + 2), (92, y - 8)], 8, (190, 200, 206))
        s.line([(72, y - 2), (74, y - 2.6)], 13, (224, 160, 66))
    s.disc(36, 28, 14, (204, 104, 56))
    s.save("gun")


def edges():
    """Bright at the edges of the screen, nothing in the middle. The display gives it a colour."""
    y, x = np.mgrid[0:180, 0:320]
    a, b = np.abs(x / 159.5 - 1), np.abs(y / 89.5 - 1)
    far = (a**4 + b**4) ** 0.25
    out = np.full((180, 320, 4), 255.0)
    out[..., 3] = 235 * ramp(far, 0.72, 1.12) ** 1.3
    Image.fromarray(out.astype(np.uint8), "RGBA").save(OUT / "edges.png", optimize=True)


def glow():
    """A flash: very bright in the middle, with a few rays, and dark long before its edge."""
    y, x = np.mgrid[0:128, 0:128] / 63.5 - 1
    far, turn = np.hypot(x, y), np.arctan2(y, x)
    rays = sum(np.clip(np.cos((turn - a) / 2), 0, 1) ** p * w for a, p, w in ((0.3, 90, 0.9), (1.7, 140, 0.7), (2.9, 80, 0.8), (-1.1, 120, 1.0), (-2.3, 100, 0.6)))
    light = np.clip(1 - far * 1.05, 0, 1) ** 5 + np.clip(1 - far * 1.05, 0, 1) ** 3 * rays * 0.5
    out = np.full((128, 128, 4), 255.0)
    out[..., 3] = 255 * np.clip(light, 0, 1)
    Image.fromarray(out.astype(np.uint8), "RGBA").save(OUT / "flash.png", optimize=True)


if __name__ == "__main__":
    glow()
    logo()
    signs()
    edges()
