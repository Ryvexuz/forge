#!/usr/bin/env python3
"""Draws the board at the landing, the signs, the marks on walls and the pictures of the menus. Needs numpy and Pillow.

    make_pictures.py FONT FOLDER

FONT is fonts/Limelight-Regular.ttf. The map is drawn from the same formulas as the ground in tools/2_ground.luau.
"""
import math
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

FONT, OUT = sys.argv[1], Path(sys.argv[2])
INK, PAPER, RED, LAKE = (38, 36, 38), (222, 207, 168), (158, 48, 32), (112, 152, 160)
rng = np.random.default_rng(7)


def font(size):
    return ImageFont.truetype(FONT, size)


def cloudy(w, h, cell, seed):
    r = np.random.default_rng(seed)
    small = Image.fromarray((r.random((max(2, h // cell), max(2, w // cell))) * 255).astype("uint8"))
    return np.asarray(small.resize((w, h), Image.BICUBIC), float) / 255


def aged(picture, seed, strong=1.0):
    """Paper that has been outside: stains, folds and darker edges."""
    a = np.asarray(picture, float)
    h, w = a.shape[:2]
    stain = 1 - 0.13 * strong * cloudy(w, h, 90, seed) - 0.06 * strong * cloudy(w, h, 18, seed + 1)
    y, x = np.mgrid[0:h, 0:w]
    edge = np.minimum(np.minimum(x, w - 1 - x), np.minimum(y, h - 1 - y))
    stain *= 1 - 0.22 * strong * np.exp(-edge / 16)
    for at in (w / 2, w / 2 + 2):
        stain *= 1 - 0.05 * strong * np.exp(-np.abs(x - at) / 1.5)
    stain = stain + 0.02 * np.random.default_rng(seed + 2).standard_normal((h, w))
    a[..., :3] = np.clip(a[..., :3] * stain[..., None], 0, 255)
    return Image.fromarray(a.astype("uint8"))


def shore(x):
    return 2 + 7 * np.sin(x / 41 + 0.4) + 3 * np.sin(x / 17 + 2) - 5 * np.exp(-(x / 26) ** 2)


def the_map(w, h):
    """The bay from above, the lake at the top."""
    west, east, north = -58.0, 56.0, -50.0
    k = w / (east - west)
    here = lambda x, z: ((x - west) * k, (z - north) * k)
    y, x = np.mgrid[0:h, 0:w]
    x, z = x / k + west, y / k + north
    ax, az, bx, bz = -32, 6, -38, -15
    t = np.clip(((x - ax) * (bx - ax) + (z - az) * (bz - az)) / ((bx - ax) ** 2 + (bz - az) ** 2), 0, 1)
    spit = np.hypot(x - ax - t * (bx - ax), z - az - t * (bz - az)) < 4.4
    head = np.hypot(x - 38, z - 13) < 14.5
    land = (z > shore(x)) | spit | head
    page = np.zeros((h, w, 3))
    page[:] = PAPER
    page[~land] = LAKE
    # Lines of water along the shore.
    solid = Image.fromarray((land * 255).astype("uint8"))
    for far, share in ((7, 0.55), (15, 0.35), (25, 0.2)):
        wide = np.asarray(solid.filter(ImageFilter.GaussianBlur(far)), float)
        line = (np.abs(wide - 22) < 7) & ~land
        page[line] = page[line] * (1 - share) + np.array(INK) * share
    rim = np.asarray(solid.filter(ImageFilter.FIND_EDGES).filter(ImageFilter.MaxFilter(3))) > 90
    page[rim] = INK
    # Hatches on the slope of the headland.
    away = np.hypot(x - 38, z - 13)
    turn = np.arctan2(z - 13, x - 38)
    hatch = (away > 10.5) & (away < 14.2) & (np.mod(turn * 14, 1) < 0.16) & land
    page[hatch] = INK
    picture = Image.fromarray(page.astype("uint8"))
    d = ImageDraw.Draw(picture)
    d.line([here(*p) for p in ((8, 62), (5, 58), (3.5, 48), (1.5, 30), (0, 16), (0, 9.6))], fill=INK, width=13, joint="curve")
    d.line([here(*p) for p in ((8, 62), (5, 58), (3.5, 48), (1.5, 30), (0, 16), (0, 9.6))], fill=(244, 234, 204), width=8, joint="curve")

    def dashed(points):
        run = 0.0
        for (x0, z0), (x1, z1) in zip(points, points[1:]):
            long = math.hypot(x1 - x0, z1 - z0)
            for i in range(int(long / 0.25)):
                if (run + i * 0.25) % 2.6 < 1.5:
                    p = here(x0 + (x1 - x0) * i * 0.25 / long, z0 + (z1 - z0) * i * 0.25 / long)
                    d.ellipse([p[0] - 2.6, p[1] - 2.6, p[0] + 2.6, p[1] + 2.6], fill=RED)
            run += long

    dashed([(2.5, 30.5), (6, 30.6), (11, 33.4), (19, 34.5), (27, 31), (32, 25), (36, 17)])
    dashed([(0, 13.5), (-5, 7.4), (-14, 4.4), (-24, 4.4), (-32, 3), (-36, -6), (-38, -13.5)])
    d.rectangle([*here(-1.4, -21), *here(1.4, 9.6)], fill=(150, 116, 78), outline=INK, width=2)
    d.rectangle([*here(-3.2, -22.5), *here(3.2, -17.5)], fill=(150, 116, 78), outline=INK, width=2)

    def house(cx, cz, wide, deep, turn, color):
        a = math.radians(-turn)
        corners = [here(cx + u * math.cos(a) - v * math.sin(a), cz + u * math.sin(a) + v * math.cos(a))
                   for u, v in ((-wide / 2, -deep / 2), (wide / 2, -deep / 2), (wide / 2, deep / 2), (-wide / 2, deep / 2))]
        d.polygon(corners, fill=color, outline=INK, width=3)

    house(15, 24, 8.4, 5.8, -50, RED)
    house(-14, 14, 6.4, 8.2, -20, (120, 92, 70))
    # Trees along the road.
    for _ in range(150):
        px, pz = rng.uniform(west, east), rng.uniform(40, 60)
        if abs(px - 4) < 7:
            continue
        cx, cy = here(px, pz)
        d.polygon([(cx, cy - 13), (cx - 5, cy + 2), (cx + 5, cy + 2)], fill=(98, 116, 82), outline=INK)
    # The five lamps, with their numbers and names.
    small = font(25)
    for number, (px, pz, name, dx, dy) in enumerate((
            (6.6, 38, "Road", 26, -14), (38.6, 14.2, "Headland", -52, 24), (-3.7, 14.6, "Landing", -92, 30),
            (-38.6, -14.2, "Spit", 56, -16), (2.75, -19.6, "Jetty", 30, -14)), 1):
        cx, cy = here(px, pz)
        for ray in range(12):
            a = ray * math.pi / 6
            d.line([cx + 15 * math.cos(a), cy + 15 * math.sin(a), cx + 25 * math.cos(a), cy + 25 * math.sin(a)], fill=RED, width=3)
        d.ellipse([cx - 15, cy - 15, cx + 15, cy + 15], fill=(248, 196, 84), outline=INK, width=3)
        d.text((cx, cy - 1), str(number), font=font(21), fill=INK, anchor="mm")
        d.text((cx + dx, cy + dy), name, font=small, fill=INK)
    cx, cy = here(7.4, 21.4)
    d.ellipse([cx - 7, cy - 7, cx + 7, cy + 7], fill=RED)
    d.text((cx - 62, cy), "you are here", font=font(19), fill=RED, anchor="rm")
    d.text((*here(-22, -36),), "The Lake", font=font(38), fill=(52, 86, 96), anchor="mm")
    # A compass, north up.
    cx, cy = here(46, -36)
    d.polygon([(cx, cy - 34), (cx - 9, cy + 6), (cx, cy)], fill=INK)
    d.polygon([(cx, cy - 34), (cx + 9, cy + 6), (cx, cy)], fill=PAPER, outline=INK)
    d.text((cx, cy + 22), "N", font=font(24), fill=INK, anchor="mm")
    d.rectangle([3, 3, w - 4, h - 4], outline=INK, width=4)
    return picture


def times(w, h):
    page = Image.new("RGB", (w, h), PAPER)
    d = ImageDraw.Draw(page)
    d.rectangle([14, 14, w - 15, 96], fill=RED)
    d.text((w / 2, 54), "M. F.  HILDA", font=font(42), fill=(244, 232, 200), anchor="mm")
    d.text((w / 2, 126), "leaves the other side", font=font(20), fill=INK, anchor="mm")
    y = 154
    for hour, what in (("6.40", "daily"), ("9.10", "daily"), ("12.30", "not on Sundays"), ("15.20", "daily"), ("18.00", "daily")):
        d.text((34, y), hour, font=font(30), fill=INK)
        d.text((w - 34, y + 8), what, font=font(21), fill=INK, anchor="ra")
        d.line([24, y + 42, w - 24, y + 42], fill=(150, 138, 110), width=2)
        y += 50
    d.rectangle([18, y + 4, w - 19, y + 58], outline=RED, width=4)
    d.text((34, y + 11), "21.40", font=font(34), fill=RED)
    d.text((w - 34, y + 20), "the last one", font=font(23), fill=RED, anchor="ra")
    d.text((w / 2, y + 88), "After dark she only lands", font=font(22), fill=INK, anchor="mm")
    d.text((w / 2, y + 116), "if all five lamps are lit.", font=font(22), fill=INK, anchor="mm")
    return page


def board():
    whole = Image.new("RGBA", (1536, 1152), (0, 0, 0, 0))
    for page, at, turn, seed in ((aged(times(440, 620), 3), (60, 250), 0.8, 1), (aged(the_map(930, 880), 9), (550, 130), -0.7, 2)):
        page = page.convert("RGBA").rotate(turn, Image.BICUBIC, expand=True)
        whole.paste(page, at, page)
    note = Image.new("RGB", (330, 170), (232, 226, 204))
    d = ImageDraw.Draw(note)
    for row, line in enumerate(("Matches are in the box.", "Thank you!", "        the keeper")):
        d.text((20, 22 + row * 44), line, font=font(24), fill=(40, 52, 96))
    note = aged(note, 21, 0.6).convert("RGBA").rotate(3, Image.BICUBIC, expand=True)
    whole.paste(note, (110, 920), note)
    d = ImageDraw.Draw(whole)
    d.text((290, 170), "FERRY", font=font(112), fill=(236, 222, 186, 255), anchor="mm")
    for x, y in ((80, 268), (488, 262), (570, 146), (1464, 136), (570, 994), (1466, 1000), (270, 934)):
        d.ellipse([x - 8, y - 8, x + 8, y + 8], fill=(60, 56, 54, 255))
    whole.save(OUT / "board.png", optimize=True)


def signs():
    """One picture with three arrows below each other."""
    whole = Image.new("RGBA", (768, 576), (0, 0, 0, 0))
    d = ImageDraw.Draw(whole)
    for row, word in enumerate(("HEADLAND", "JETTY", "SPIT")):
        d.text((384, row * 192 + 96), word, font=font(112), fill=(34, 32, 34, 255), anchor="mm")
    a = np.asarray(whole, float)
    a[..., 3] *= np.clip(1.25 - 0.9 * cloudy(768, 576, 7, 5) ** 3, 0, 1)
    Image.fromarray(a.astype("uint8")).save(OUT / "signs.png", optimize=True)


def ground():
    """What boots leave in front of a door, and what wheels leave on a road."""
    n = 512
    y, x = np.mgrid[0:n, 0:n] / n - 0.5
    worn = np.clip(1.15 - 2.5 * np.hypot(x, y * 1.15) + 0.9 * (cloudy(n, n, 60, 10) - 0.5), 0, 1) * (0.7 + 0.3 * cloudy(n, n, 7, 11))
    out = np.zeros((n, n, 4))
    out[..., :3] = np.array((96, 80, 60)) * (0.8 + 0.4 * cloudy(n, n, 8, 12))[..., None]
    out[..., 3] = 225 * worn
    Image.fromarray(np.clip(out, 0, 255).astype("uint8")).save(OUT / "trodden.png", optimize=True)
    w, h = 420, 754
    y, x = np.mgrid[0:h, 0:w]
    side = np.abs(x / w - 0.5) * 2.9 + 0.05 * (cloudy(w, h, 80, 13) - 0.5)
    rut = np.exp(-((side - 0.72) / 0.2) ** 2) * (0.62 + 0.5 * cloudy(w, h, 50, 14))
    earth = 0.75 * np.exp(-(side / 0.3) ** 2) * np.clip(1.6 * cloudy(w, h, 34, 15) - 0.25, 0, 1)
    rim = 0.6 * np.exp(-((side - 1.3) / 0.13) ** 2) * np.clip(1.7 * cloudy(w, h, 30, 16) - 0.3, 0, 1)
    ends = np.clip(np.minimum(y, h - 1 - y) / 150, 0, 1)
    out = np.zeros((h, w, 4))
    share = np.clip(earth + rim, 0, 1)[..., None]
    out[..., :3] = (np.array((92, 84, 74)) * (1 - share) + np.array((88, 72, 48)) * share) * (0.82 + 0.36 * cloudy(w, h, 6, 17))[..., None]
    out[..., 3] = 205 * np.clip(rut + earth + rim, 0, 1) * ends * np.clip((w / 2 - np.abs(x - w / 2)) / 14, 0, 1)
    Image.fromarray(np.clip(out, 0, 255).astype("uint8")).save(OUT / "ruts.png", optimize=True)


def ferry():
    """The ferry on the lake with five lamps, for the menus: light lines and lit windows on nothing."""
    k = 2
    w, h = 1120 * k, 330 * k
    whole = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    glow = Image.new("RGBA", (w, h), (255, 160, 60, 0))
    d, g = ImageDraw.Draw(whole), ImageDraw.Draw(glow)
    line, warm = (255, 241, 214, 255), (255, 197, 106, 255)
    s = lambda *p: [v * k for v in p]
    # Hull, saloon, wheelhouse, funnel and mast.
    d.polygon(s(250, 196, 640, 196, 612, 246, 288, 246), fill=line)
    d.rectangle(s(300, 146, 500, 192), fill=line)
    d.rectangle(s(290, 138, 512, 146), fill=line)
    d.rectangle(s(330, 96, 420, 138), fill=line)
    d.rectangle(s(320, 88, 430, 96), fill=line)
    d.polygon(s(446, 138, 450, 98, 474, 98, 478, 138), fill=line)
    d.rectangle(s(373, 28, 377, 90), fill=line)
    d.line(s(375, 32, 610, 160), fill=line, width=2 * k)
    d.line(s(375, 32, 262, 194), fill=line, width=2 * k)
    d.rectangle(s(608, 150, 612, 198), fill=line)
    for i in range(1, 9):
        x, y = 375 + 235 * i / 9, 32 + 128 * i / 9 + 9 * math.sin(math.pi * i / 9)
        d.ellipse(s(x - 4, y - 4, x + 4, y + 4), fill=warm)
        g.ellipse(s(x - 13, y - 13, x + 13, y + 13), fill=(255, 160, 60, 150))
    for x in (312, 350, 388, 426, 464):
        d.rectangle(s(x, 156, x + 26, 180), fill=warm)
        g.rectangle(s(x - 12, 146, x + 38, 192), fill=(255, 160, 60, 110))
    for x in (338, 366, 394):
        d.rectangle(s(x, 104, x + 20, 122), fill=warm)
    # Five lamps on their posts along the shore.
    for i in range(5):
        x, top = 748 + i * 78, 150 - (34 if i == 3 else 0)
        d.rectangle(s(x, top, x + 5, 238), fill=line)
        d.rectangle(s(x - 26, top, x + 5, top + 5), fill=line)
        d.polygon(s(x - 34, top + 22, x - 27, top + 12, x - 19, top + 12, x - 12, top + 22), fill=line)
        d.rectangle(s(x - 31, top + 24, x - 15, top + 46), fill=warm)
        g.ellipse(s(x - 60, top, x + 14, top + 74), fill=(255, 160, 60, 150))
    # Water.
    for row, (y, long, shift) in enumerate(((258, 1, 0), (276, 0.86, 40), (294, 0.62, 10))):
        points = [(x * k, (y + 4.5 * math.sin((x + shift) / 15)) * k) for x in range(int(560 - 540 * long), int(560 + 540 * long), 3)]
        d.line(points, fill=(255, 241, 214, 220 - row * 60), width=4 * k, joint="curve")
    out = Image.alpha_composite(glow.filter(ImageFilter.GaussianBlur(11 * k)), whole)
    out.resize((w // k, h // k), Image.LANCZOS).save(OUT / "ferry.png", optimize=True)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    for make in (board, signs, ground, ferry):
        make()
