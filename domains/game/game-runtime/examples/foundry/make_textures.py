#!/usr/bin/env python3
"""Writes the pictures of this game to textures/. They are made of noise and numbers only.

Surfaces repeat without a seam. Each has a colour, a normal map and a map with roughness in green
and metal in blue, as glTF wants them. The sky is a Radiance file, because its sun and its horizon
are brighter than white.
"""

import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).parent
OUT = HERE / "textures"


def noise(size, power, seed, stretch=(1, 1)):
    """Repeating noise from 0 to 1. A higher power gives larger, softer spots."""
    dice = np.random.default_rng(seed)
    fy = np.fft.fftfreq(size)[:, None] * size * stretch[1]
    fx = np.fft.fftfreq(size)[None, :] * size * stretch[0]
    far = np.sqrt(fx * fx + fy * fy)
    far[0, 0] = 1
    waves = np.fft.fft2(dice.standard_normal((size, size))) / far**power
    waves[0, 0] = 0
    out = np.real(np.fft.ifft2(waves))
    out = (out - out.mean()) / (out.std() * 5) + 0.5
    return np.clip(out, 0, 1)


def ramp(x, low, high):
    x = np.clip((x - low) / (high - low), 0, 1)
    return x * x * (3 - 2 * x)


def mix(a, b, share):
    a, b = np.asarray(a, float), np.asarray(b, float)
    share = np.asarray(share)[..., None]
    return a * (1 - share) + b * share


def blur(field, radius):
    """Soft edges, over the seam too."""
    size = field.shape[0]
    pad = int(radius * 3) + 1
    wide = np.pad(field, pad, mode="wrap")
    x = np.arange(-pad, pad + 1)
    kernel = np.exp(-x * x / (2 * radius * radius))
    kernel /= kernel.sum()
    wide = np.apply_along_axis(lambda r: np.convolve(r, kernel, "same"), 0, wide)
    wide = np.apply_along_axis(lambda r: np.convolve(r, kernel, "same"), 1, wide)
    return wide[pad:pad + size, pad:pad + size]


def normals(height, strength):
    """From heights in pixels. Green points up in the picture, as glTF wants it."""
    dx = (np.roll(height, -1, 1) - np.roll(height, 1, 1)) * strength / 2
    dy = (np.roll(height, -1, 0) - np.roll(height, 1, 0)) * strength / 2
    n = np.stack([-dx, dy, np.ones_like(dx)], -1)
    return n / np.linalg.norm(n, axis=-1, keepdims=True) * 0.5 + 0.5


def save(name, color, height, strength, rough, metal, quality=88):
    """`color` in sRGB from 0 to 1. The ground of a level has no use for the third picture."""
    size = color.shape[0]
    full = np.broadcast_to

    def write(kind, data, q):
        data = np.clip(data * 255 + 0.5, 0, 255).astype(np.uint8)
        Image.fromarray(data).save(OUT / f"{name}_{kind}.jpg", quality=q, subsampling=0)
    write("color", color, quality)
    write("normal", normals(height, strength), 80)
    if rough is None:
        return
    hollow = np.clip(1 - 0.5 * ramp(blur(height, size / 128) - height, 0, 0.6), 0, 1)
    write("rough", np.stack([hollow, full(rough, (size, size)), full(metal, (size, size))], -1), 85)


def grid(size):
    y, x = np.mgrid[0:size, 0:size] / size
    return x, y


def tiles(size, columns, rows, shift, gap, wobble=None):
    """Bricks: a number for each, the way to its nearest edge in pixels, and places in it."""
    x, y = grid(size)
    if wobble is not None:
        x = x + wobble[0]
        y = y + wobble[1]
    row = np.floor(y * rows)
    u = x * columns + shift * (row % 2)
    column = np.floor(u) % columns
    inside_x, inside_y = u - np.floor(u), y * rows - row
    edge = np.minimum(np.minimum(inside_x, 1 - inside_x) * size / columns,
                      np.minimum(inside_y, 1 - inside_y) * size / rows)
    number = ((row % rows) * columns + column).astype(int)
    return number, edge - gap, inside_x, inside_y


def brick():
    size = 1024
    wob = [(noise(size, 1.6, s) - 0.5) * 0.006 for s in (1, 2)]
    number, edge, _, _ = tiles(size, 6, 16, 0.5, 4, wob)
    dice = np.random.default_rng(5)
    shade = dice.random(96)[number]
    kind = dice.random(96)[number]
    fine, soft = noise(size, 0.7, 3), noise(size, 1.6, 4)
    face = ramp(edge, 0, 7)
    color = mix((0.50, 0.235, 0.155), (0.66, 0.35, 0.22), shade)
    color = mix(color, (0.30, 0.17, 0.15), ramp(kind, 0.80, 0.86))
    color = mix(color, (0.72, 0.47, 0.32), ramp(kind, 0.08, 0.02))
    color = color * (0.72 + 0.56 * fine)[..., None]
    mortar = mix((0.42, 0.38, 0.34), (0.30, 0.27, 0.25), soft)
    color = mix(mortar, color, face)
    color = mix(color, (0.10, 0.085, 0.08), 0.65 * ramp(soft, 0.55, 0.9))
    height = face * (0.75 + 0.35 * shade) + fine * 0.35 - 0.3 * ramp(soft, 0.72, 0.8) * face
    save("brick", color, height, 5, 0.94 - 0.12 * fine, 0)


def setts():
    """The ground of the yard: worn stones with soot between them."""
    size = 1024
    wob = [(noise(size, 1.5, s) - 0.5) * 0.02 for s in (11, 12)]
    number, edge, _, _ = tiles(size, 8, 12, 0.5, 5, wob)
    dice = np.random.default_rng(6)
    shade = dice.random(96)[number]
    fine, soft = noise(size, 0.8, 13), noise(size, 1.7, 14)
    face = ramp(edge, 0, 16)
    color = mix((0.27, 0.265, 0.275), (0.40, 0.375, 0.355), shade)
    color = mix(color, (0.34, 0.29, 0.25), ramp(noise(size, 2, 15), 0.5, 0.8))
    color = color * (0.75 + 0.5 * fine)[..., None]
    color = mix((0.10, 0.09, 0.085), color, face)
    color = mix(color, (0.13, 0.115, 0.11), 0.6 * ramp(soft, 0.5, 0.85))
    height = face * (0.9 + 0.4 * shade) + 0.3 * fine
    save("setts", color, height, 6, None, None)


def slag():
    """Loose cinders outside of the way."""
    size = 1024
    big, mid, fine = noise(size, 1.5, 21), noise(size, 1.0, 22), noise(size, 0.4, 23)
    color = mix((0.13, 0.115, 0.11), (0.31, 0.26, 0.225), ramp(big * 0.6 + mid * 0.4, 0.3, 0.75))
    color = mix(color, (0.40, 0.22, 0.13), 0.5 * ramp(mid, 0.64, 0.8))
    color = color * (0.6 + 0.8 * fine)[..., None]
    save("slag", color, mid * 1.6 + fine * 0.9, 6, None, None)


def plate():
    """Floor plates of steel with raised bars, four by four of them."""
    size = 1024
    x, y = grid(size)
    n = 16
    u, v = x * n, y * n
    cell = (np.floor(u) + np.floor(v)) % 2
    fu, fv = u % 1 - 0.5, v % 1 - 0.5
    a, b = (fu + fv) / math.sqrt(2), (fu - fv) / math.sqrt(2)
    long, wide = np.where(cell == 0, a, b), np.where(cell == 0, b, a)
    bar = 1 - ramp(np.sqrt((long / 0.42) ** 2 + (wide / 0.12) ** 2), 0.75, 1.05)
    seam = np.minimum(np.minimum(x * 2 % 1, 1 - x * 2 % 1), np.minimum(y * 2 % 1, 1 - y * 2 % 1))
    seam = ramp(seam * size / 2, 2, 6)
    fine, soft = noise(size, 0.6, 31), noise(size, 1.7, 32)
    scratch = noise(size, 0.9, 33, (0.06, 1))
    color = mix((0.33, 0.33, 0.345), (0.47, 0.465, 0.46), bar * 0.7 + 0.3 * scratch)
    color = mix(color, (0.30, 0.17, 0.10), 0.75 * ramp(soft, 0.55, 0.85) * (1 - 0.6 * bar))
    color = mix((0.05, 0.05, 0.05), color * (0.8 + 0.4 * fine)[..., None], seam)
    rust = ramp(soft, 0.55, 0.85)
    rough = 0.55 - 0.2 * bar + 0.35 * rust + 0.15 * (fine - 0.5)
    save("plate", color, bar * 1.2 + seam * 1.5 + 0.15 * fine, 4, rough, 1 - 0.7 * rust)


def iron():
    """Dark cast iron with scratches and a little rust."""
    size = 512
    fine, soft = noise(size, 0.7, 41), noise(size, 1.6, 42)
    scratch = noise(size, 0.8, 43, (0.05, 1)) * 0.5 + noise(size, 0.8, 44, (1, 0.05)) * 0.5
    rust = ramp(soft * 0.7 + fine * 0.3, 0.55, 0.75)
    color = mix((0.36, 0.365, 0.385), (0.50, 0.50, 0.51), ramp(scratch, 0.5, 0.8))
    color = mix(color, (0.42, 0.22, 0.13), 0.7 * rust)
    color = color * (0.8 + 0.4 * fine)[..., None]
    rough = 0.42 + 0.22 * fine + 0.32 * rust - 0.12 * ramp(scratch, 0.6, 0.8)
    save("iron", color, fine * 0.8 + scratch * 0.6 + rust * 0.6, 2.2, rough, 1 - 0.75 * rust)


def paint():
    """White paint that has come off here and there. Materials give it a colour."""
    size = 512
    fine, soft, mid = noise(size, 0.7, 51), noise(size, 1.6, 52), noise(size, 1.1, 53)
    off = ramp(mid * 0.65 + fine * 0.35, 0.63, 0.67)
    color = mix((0.93, 0.93, 0.93), (0.70, 0.69, 0.67), ramp(soft, 0.35, 0.8))
    color = color * (0.9 + 0.2 * fine)[..., None]
    color = mix(color, (0.30, 0.25, 0.23), off)
    rough = 0.42 + 0.2 * soft + 0.15 * off
    save("paint", color, (1 - off) * 1.1 + 0.25 * fine, 2.2, rough, 0.8 * off)


def hazard():
    size = 512
    x, y = grid(size)
    fine, mid = noise(size, 0.7, 61), noise(size, 1.1, 62)
    band = np.abs(((x + y) * 2) % 1 - 0.5) * 2
    dark = ramp(band, 0.47, 0.53)
    color = mix((0.95, 0.62, 0.07), (0.07, 0.065, 0.065), dark)
    off = ramp(mid * 0.6 + fine * 0.4, 0.60, 0.65)
    color = mix(color, (0.31, 0.25, 0.22), off)
    color = color * (0.82 + 0.3 * fine)[..., None]
    save("hazard", color, (1 - off) * 1.0 + 0.3 * fine, 2.2, 0.5 + 0.2 * fine, 0.8 * off)


def wood():
    """Four boards, the grain along x."""
    size = 512
    x, y = grid(size)
    board = np.floor(y * 4).astype(int) % 4
    edge = np.minimum(y * 4 % 1, 1 - y * 4 % 1) * size / 4
    grain = noise(size, 1.0, 71, (0.07, 1))
    rings = noise(size, 1.7, 72, (0.16, 1))
    fine = noise(size, 0.5, 73)
    shade = np.array([0.25, 0.8, 0.5, 0.95])[board]
    line = 0.5 + 0.5 * np.sin(rings * 60)
    color = mix((0.35, 0.215, 0.125), (0.56, 0.375, 0.225), shade * 0.5 + grain * 0.5)
    color = mix(color, (0.24, 0.145, 0.085), 0.45 * ramp(line, 0.6, 1))
    color = color * (0.8 + 0.4 * fine)[..., None] * (0.35 + 0.65 * ramp(edge, 1, 5))[..., None]
    height = ramp(edge, 0, 6) * 2 + line * 0.5 + grain * 0.8
    save("wood", color, height, 2.4, 0.82, 0)


def cast():
    """Poured concrete with the marks of its boards."""
    size = 1024
    x, y = grid(size)
    fine, soft, mid = noise(size, 0.7, 81), noise(size, 1.7, 82), noise(size, 1.1, 83)
    rows = np.minimum(y * 5 % 1, 1 - y * 5 % 1) * size / 5
    drips = noise(size, 1.3, 84, (1, 0.08))
    color = mix((0.36, 0.35, 0.34), (0.52, 0.50, 0.475), soft * 0.6 + mid * 0.4)
    color = mix(color, (0.17, 0.155, 0.15), 0.6 * ramp(drips, 0.55, 0.85))
    color = color * (0.85 + 0.3 * fine)[..., None] * (0.7 + 0.3 * ramp(rows, 0, 4))[..., None]
    pits = ramp(fine, 0.78, 0.9)
    save("cast", color, ramp(rows, 0, 4) * 0.8 + mid * 1.2 - pits * 1.2, 3, 0.88 - 0.1 * soft, 0)


def sheet():
    """Corrugated iron, waves along x."""
    size = 512
    x, y = grid(size)
    wave = 0.5 + 0.5 * np.cos(x * math.tau * 12)
    fine, soft = noise(size, 0.7, 91), noise(size, 1.5, 92, (1, 0.35))
    rust = ramp(soft * 0.8 + fine * 0.2, 0.45, 0.7)
    lap = ramp(np.minimum(y * 2 % 1, 1 - y * 2 % 1) * size / 2, 1, 5)
    color = mix((0.40, 0.42, 0.44), (0.44, 0.235, 0.135), rust)
    color = color * (0.72 + 0.35 * fine + 0.12 * wave)[..., None] * (0.5 + 0.5 * lap)[..., None]
    save("sheet", color, wave * 9 + fine * 0.5, 1.0, 0.5 + 0.4 * rust, 0.9 - 0.7 * rust)


def melt():
    """Liquid iron with a dark skin that has torn. The colour glows too."""
    size = 512
    big, mid = noise(size, 1.9, 101), noise(size, 1.25, 102)
    crack = np.abs(big - 0.5) * 3 + (mid - 0.5) * 0.35
    hot = 1 - ramp(crack, 0.02, 0.34)
    warm = 1 - ramp(crack, 0.2, 0.6)
    glow = mix((0.30, 0.035, 0.0), (1.0, 0.33, 0.03), warm)
    glow = mix(glow, (1.0, 0.86, 0.42), hot)
    save("melt", mix((0.12, 0.08, 0.07), (0.4, 0.2, 0.1), warm), crack * 3, 2, 0.8, 0)
    data = np.clip(glow * 255, 0, 255).astype(np.uint8)
    Image.fromarray(data).save(OUT / "melt_glow.jpg", quality=90, subsampling=0)


def cloth():
    size = 256
    x, y = grid(size)
    weave = np.sin(x * math.tau * 64) * np.sin(y * math.tau * 64)
    fine, soft = noise(size, 0.7, 111), noise(size, 1.6, 112)
    color = mix((0.95, 0.95, 0.95), (0.66, 0.64, 0.62), ramp(soft, 0.35, 0.8))
    color = color * (0.86 + 0.2 * fine + 0.05 * weave)[..., None]
    save("cloth", color, weave * 0.4 + fine * 0.8 + soft, 1.6, 0.9, 0)


def sprites():
    """Pictures of particles: four by four puffs of smoke and as many tongues of fire."""
    cell, count = 128, 4
    y, x = np.mgrid[0:cell, 0:cell] / (cell - 1) * 2 - 1
    r = np.sqrt(x * x + y * y)
    smoke = np.zeros((cell * count, cell * count, 4))
    fire = np.zeros_like(smoke)
    for k in range(count * count):
        a, b = noise(cell, 1.5, 200 + k), noise(cell, 1.0, 300 + k)
        puff = a * 0.75 + b * 0.35
        cover = (1 - ramp(r + (puff - 0.5) * 1.1, 0.30, 0.95)) * (1 - ramp(r, 0.75, 0.98))
        light = 0.62 + 0.55 * (puff - 0.3) - 0.22 * y
        place = np.s_[k // count * cell:(k // count + 1) * cell, k % count * cell:(k % count + 1) * cell]
        smoke[place] = np.dstack([np.clip(light, 0, 1)] * 3 + [cover * (0.6 + 0.4 * puff)])
        # A flame is narrow at its tip and has no hard foot.
        sway = (a - 0.5) * 1.0 * (0.4 - 0.6 * y)
        wide = 0.62 * np.clip((y + 1.0) / 1.5, 0, 1) ** 0.7 * np.clip((1.0 - y) / 0.55, 0, 1) ** 0.5
        body = 1 - ramp(np.abs(x + sway) / np.maximum(wide, 1e-3), 0.25, 1.0)
        body = body * (0.45 + 0.75 * ramp(b, 0.25, 0.7)) * (1 - ramp(r, 0.8, 0.98))
        heat = np.clip(body * 1.25, 0, 1)
        fire[place] = np.dstack([np.clip(heat * 1.5, 0, 1), heat**1.5 * 0.9, heat**3 * 0.7, heat])
    for name, data in (("smoke", smoke), ("fire", fire)):
        data = np.clip(data * 255, 0, 255).astype(np.uint8)
        Image.fromarray(data, "RGBA").save(OUT / f"{name}.png", optimize=True)


def skyline(width, dice):
    """Roofs and chimneys of the town, as heights in degrees for each column of the sky."""
    top = np.full(width, 0.6)
    degrees = width / 360
    at = 0.0
    while at < 360:
        wide = dice.uniform(3, 11)
        tall = dice.uniform(1.2, 4.6)
        a, b = int(at * degrees), int(min(at + wide, 360) * degrees)
        shape = dice.random()
        span = np.arange(b - a)
        if shape < 0.35:
            teeth = max(2, int(wide / 2.2))
            top[a:b] = np.maximum(top[a:b], tall + 1.0 * (1 - (span / max(1, b - a) * teeth) % 1))
        elif shape < 0.6:
            top[a:b] = np.maximum(top[a:b], tall + 1.2 * (1 - np.abs(span / max(1, b - a) * 2 - 1)))
        else:
            top[a:b] = np.maximum(top[a:b], tall)
        for _ in range(dice.integers(0, 3)):
            c = int(dice.uniform(at + 0.6, at + wide) * degrees) % width
            thick = max(3, int(dice.uniform(0.35, 0.8) * degrees))
            top[c:c + thick] = np.maximum(top[c:c + thick], tall + dice.uniform(3, 9))
        at += wide * dice.uniform(0.6, 1.1)
    return top


def write_hdr(path, light):
    """A Radiance picture with one length for each line of a channel."""
    height, width, _ = light.shape
    most = np.maximum(light.max(-1), 1e-9)
    power = np.floor(np.log2(most)) + 1
    scale = 256 / 2.0**power
    data = np.dstack([np.clip(light * scale[..., None], 0, 255), power + 128]).astype(np.uint8)
    out = bytearray(b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n")
    out += f"-Y {height} +X {width}\n".encode()
    for line in data:
        out += bytes([2, 2, width >> 8, width & 255])
        for channel in line.T:
            at = 0
            while at < width:
                run = 1
                while at + run < width and run < 127 and channel[at + run] == channel[at]:
                    run += 1
                if run > 2:
                    out += bytes([128 + run, channel[at]])
                    at += run
                    continue
                end = at
                while end < width and end - at < 128:
                    if end + 2 < width and channel[end] == channel[end + 1] == channel[end + 2]:
                        break
                    end += 1
                out += bytes([end - at]) + channel[at:end].tobytes()
                at = end
    path.write_bytes(bytes(out))


# Where the sun stands, as the levels have it too: around the upright axis and above the ground.
SUN_TURN, SUN_HEIGHT = 205.0, 13.0


def sky(name, night):
    """The evening over the works, or the same later on."""
    width, height = 2048, 1024
    v, u = np.mgrid[0:height, 0:width]
    up = 90 - (v + 0.5) / height * 180
    turn = (u + 0.5) / width * 360
    if night:
        low, middle, high = (0.16, 0.115, 0.13), (0.05, 0.06, 0.11), (0.012, 0.018, 0.045)
    else:
        low, middle, high = (1.25, 0.52, 0.22), (0.50, 0.33, 0.36), (0.075, 0.115, 0.25)
    light = mix(low, middle, ramp(up, 0, 24))
    light = mix(light, high, ramp(up, 12, 75))
    away = np.radians((turn - SUN_TURN + 180) % 360 - 180)
    height_sun = math.radians(SUN_HEIGHT)
    e = np.radians(up)
    near = np.sin(e) * math.sin(height_sun) + np.cos(e) * math.cos(height_sun) * np.cos(away)
    if not night:
        glow = np.exp((near - 1) * 9)[..., None] * np.array([1.6, 0.62, 0.2])
        glow = glow + np.exp((near - 1) * 140)[..., None] * np.array([5.0, 2.6, 1.0])
        light = light + glow
    # Long clouds, lit from below by the sun or by the furnaces of the town.
    # They lie on a flat ceiling, so they shrink towards the horizon.
    band = np.zeros((height, width))
    far = 1 / np.tan(np.radians(np.clip(up, 4, 89.9)))
    for seed, power, scale, share in ((401, 1.75, 150, 0.7), (402, 1.3, 210, 0.3)):
        part = noise(1024, power, seed, (1, 2.2))
        a = (far * np.cos(np.radians(turn)) * scale).astype(int) % 1024
        b = (far * np.sin(np.radians(turn)) * scale).astype(int) % 1024
        band += part[a, b] * share
    cover = ramp(band, 0.46, 0.64) * ramp(up, 5, 13) * (0.85 - 0.35 * ramp(up, 40, 80))
    if night:
        tone = mix((0.10, 0.065, 0.06), (0.03, 0.032, 0.05), ramp(up, 5, 45))
    else:
        side = ramp(near, 0.2, 1.0)
        tone = mix((0.30, 0.20, 0.25), (1.7, 0.72, 0.34), side * 0.85)
        tone = mix(tone, (0.17, 0.155, 0.22), ramp(up, 14, 60) * 0.8)
        tone = tone * (0.75 + 0.7 * ramp(band, 0.75, 0.5))[..., None]
    light = mix(light, tone, cover)
    dice = np.random.default_rng(77)
    if night:
        for _ in range(900):
            x, y = dice.integers(0, width), int(dice.uniform(0, 0.42) * height)
            light[y, x] += (1 - cover[y, x]) * dice.uniform(0.1, 1.2) * np.array([0.9, 0.95, 1.1])
    # Two rows of roofs, the far one paler. Windows glow in the near one.
    haze = np.array(low)
    for number, (share, tall) in enumerate(((0.42, 1.25), (0.16, 0.8))):
        top = skyline(width, np.random.default_rng(90 + number)) * tall
        inside = up < top[None, :]
        dark = haze * share + np.array([0.012, 0.012, 0.018])
        light = np.where(inside[..., None], dark, light)
        if number == 1:
            for _ in range(420):
                x = int(dice.integers(4, width - 8))
                y = dice.uniform(0.5, max(0.8, top[x] - 0.6))
                if y > 5:
                    continue
                line = int((90 - y) / 180 * height)
                light[line:line + 3, x:x + 2] = np.array([1.9, 0.9, 0.3]) * dice.uniform(0.3, 1.2)
    ground = np.array([0.055, 0.045, 0.045]) * (0.4 if night else 1.0)
    light = np.where((up < 0)[..., None], mix(haze * 0.12 + ground, ground, ramp(-up, 0, 25)), light)
    write_hdr(OUT / f"{name}.hdr", light)


def main():
    OUT.mkdir(exist_ok=True)
    for make in (brick, setts, slag, plate, iron, paint, hazard, wood, cast, sheet, melt, cloth,
                 sprites):
        make()
    sky("sky_dusk", False)
    sky("sky_night", True)


if __name__ == "__main__":
    main()
