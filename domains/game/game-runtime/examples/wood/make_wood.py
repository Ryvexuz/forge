#!/usr/bin/env python3
"""Writes the ground, the mushroom and the level of this example. Run it again after changing the script or a plant,
because the level holds sizes and hashes. Needs numpy and Pillow, and uses the tools of the Foundry beside it.
"""

import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))

import levelfile  # noqa: E402
from make_plants import painted, relief, smooth_noise  # noqa: E402
from shapes import Look, Model  # noqa: E402

levelfile.HERE = HERE

SIZE = 512  # metres along each side
HEIGHTS = 129  # points along a side
MIX = 257


def noise(seed, cells):
    """From -1 to 1 all over the wood, at any place."""
    grid = np.random.default_rng(seed).uniform(-1, 1, (cells + 2, cells + 2))

    def at(x, z):
        u, v = ((np.asarray(a, float) / SIZE + 0.5) * cells for a in (x, z))
        i, k = (np.clip(a.astype(int), 0, cells) for a in (u, v))
        fu, fv = (np.clip(a - b, 0, 1) for a, b in ((u, i), (v, k)))
        fu, fv = (f * f * (3 - 2 * f) for f in (fu, fv))
        low = grid[k, i] * (1 - fu) + grid[k, i + 1] * fu
        return low * (1 - fv) + (grid[k + 1, i] * (1 - fu) + grid[k + 1, i + 1] * fu) * fv
    return at


HILLS = [(noise(1, 4), 11.0), (noise(2, 10), 3.5), (noise(3, 34), 0.5)]
BANKS = noise(4, 60)
GLADES = noise(5, 9)


def path_x(z):
    """The path goes along z, and this is where."""
    return 26 * np.sin(z / 47) + 9 * np.sin(z / 19 + 1)


def off_path(x, z):
    """Metres to the middle of the path, nearly."""
    bend = 26 / 47 * np.cos(z / 47) + 9 / 19 * np.cos(z / 19 + 1)
    return np.abs(x - path_x(z)) / np.sqrt(1 + bend * bend)


def height(x, z):
    hills = sum(at(x, z) * much for at, much in HILLS)
    return hills - 0.25 * np.exp(-(off_path(x, z) / 2.2) ** 2)


def shares(x, z):
    """Of the forest floor, grass and the path, in bytes."""
    path = np.clip(1.6 - off_path(x, z) / 1.6 + 0.4 * BANKS(x, z), 0, 1)
    glade = np.clip(0.5 + 2.2 * (GLADES(x, z) + 0.35 * BANKS(x, z)) + 0.9 * np.exp(-(off_path(x, z) / 9) ** 2), 0, 1)
    grass = (1 - path) * glade
    out = np.stack([1 - path - grass, grass, path], -1)
    whole = np.floor(out * 255).astype(int)
    whole[..., 0] += 255 - whole.sum(-1)
    return whole


def pictures():
    folder = HERE / "textures"
    folder.mkdir(exist_ok=True)
    rng = np.random.default_rng(11)
    size = (512, 512)

    def layers(cells, less=0.55):
        return sum(smooth_noise(rng, size, (c, c)) * less**i for i, c in enumerate(cells))

    litter = np.clip(0.5 + 0.4 * layers((7, 19, 41, 83, 150), 0.8), 0, 1)
    turf = np.clip(0.5 + 0.35 * layers((9, 31, 77, 170), 0.85), 0, 1)
    earth = np.clip(0.55 + 0.3 * layers((5, 13, 37, 101), 0.6), 0, 1)
    for name, bumps, dark, light, strength in (
            ("litter", litter, (38, 29, 19), (112, 86, 54), 2.5), ("turf", turf, (30, 38, 14), (82, 94, 38), 2.0),
            ("earth", earth, (74, 58, 41), (138, 114, 84), 1.6)):
        painted(bumps, dark, light).save(folder / f"{name}.jpg", quality=88)
        relief(bumps, strength).save(folder / f"{name}_normal.jpg", quality=92)


def mushroom():
    m = Model()
    m.node("mushroom")
    stem, cap = Look("stem", (0.85, 0.78, 0.64), 0.8), Look("cap", (0.42, 0.18, 0.07), 0.45)
    m.lathe([(0.0, -0.05), (0.035, -0.05), (0.045, 0.02), (0.028, 0.07), (0.026, 0.13), (0.0, 0.13)], stem, 14)
    m.lathe([(0.0, 0.115), (0.075, 0.105), (0.1, 0.115), (0.098, 0.14), (0.07, 0.175), (0.035, 0.192), (0.0, 0.197)], cap, 20)
    return m


PLANTS = """
plant oak model @models/oak.glb on Turf every 11 size 0.8 1.35 slope 0 32 groups 60 0.35 sink 0.12 color 0.72 0.76 0.6 varied 0.2 sway 1 reach 900 solid 0.36 4
plant birch model @models/birch.glb every 10 size 0.7 1.25 slope 0 34 groups 45 0.6 sink 0.1 color 0.72 0.76 0.6 varied 0.15 sway 1.2 reach 900 solid 0.2 5
plant pine model @models/pine.glb on Litter every 6.5 size 0.7 1.3 slope 0 38 groups 80 0.25 sink 0.12 varied 0.2 sway 0.8 reach 900 solid 0.24 6
plant bush model @models/bush.glb on Turf every 5 size 0.7 1.5 slope 0 35 groups 14 0.6 sink 0.05 color 0.72 0.76 0.6 varied 0.25 sway 0.8 reach 200
plant fern model @models/fern.glb on Litter every 1.5 size 0.7 1.3 slope 0 40 groups 9 0.55 leans 0.7 varied 0.25 sway 0.6 reach 70 no-shadows
plant flower model @models/flower.glb on Turf every 0.7 size 0.8 1.4 slope 0 30 groups 6 0.65 leans 0.3 varied 0.1 sway 0.6 reach 45 no-shadows
plant boulder model @models/boulder.glb every 24 size 0.35 2 slope 0 50 leans 0.8 sink 0.2 varied 0.2 reach 300 solid 0.7 0.9
plant grass on Turf every 0.1 size 0.12 0.42 slope 0 45 color 0.2 0.3 0.07 varied 0.45 sway 1 reach 60
"""


def level():
    level = levelfile.Level("A walk in the wood")
    level.world = [f"size {SIZE} 120 {SIZE}", "gravity 0 -9.81 0", "wind 2.6 0 1.4",
                   "sky-top 0.12 0.28 0.62", "sky-horizon 0.62 0.72 0.82", "sky-ambient 0.3", "sky-air 1.5 clouds 0.15", "bounce 1",
                   "sun -0.55 -0.62 0.42 color 1 1 1 intensity 3 shadows",
                   "mist 0.005 height 6", "look natural adapt 0.6 even 0.1 0.15",
                   "navigation radius 0.4 height 1.8 climb 0.4 slope 45"]
    points = np.linspace(-SIZE / 2, SIZE / 2, HEIGHTS)
    ground = [f"size {SIZE}", "height-scale 1", "surface Grass", f"heights {HEIGHTS} {HEIGHTS}"]
    for i, z in enumerate(points):
        ground.append(f"row {i} " + " ".join(levelfile.num(round(h, 2)) for h in height(points, np.full(HEIGHTS, z))))
    for name, file, tile in (("Litter", "litter", 2.6), ("Turf", "turf", 2.2), ("Path", "earth", 2.8)):
        ground.append(f"layer {name} tile {tile} color 1 1 1 roughness 0.95 texture @textures/{file}.jpg "
                      f"normal @textures/{file}_normal.jpg")
    ground += PLANTS.strip().splitlines()
    points = np.linspace(-SIZE / 2, SIZE / 2, MIX)
    ground.append(f"mix {MIX} {MIX}")
    for i, z in enumerate(points):
        ground.append(f"mix-row {i} {bytes(shares(points, np.full(MIX, z)).ravel().tolist()).hex()}")
    level.terrain = ground

    # What a felled tree is until it lies there.
    for name, thick, tall, mass in (("oak", 0.3, 7, 900), ("birch", 0.16, 9, 300), ("pine", 0.2, 12, 500)):
        level.prefab(f"felled_{name}", (name.capitalize(), [
            f"model @models/{name}.glb", f"collider capsule {thick} {tall} dynamic {mass} offset 0 {tall / 2 + 0.1} 0"]))

    begin = 60.0
    at = lambda x, z, up=0.0: (float(x), float(height(x, z)) + up, float(z))
    level.entity("Walker", at(path_x(begin), begin, 1.0), 0, "collider capsule 0.35 1.8 character 75 friction 0 bounce 0",
                 "script @scripts/walker.luau")
    level.entity("Eyes", at(path_x(begin), begin, 1.7), 0, "camera fov 65 near 0.08 far 1200 active")
    for z, side in ((42, 2.2), (14, -2.6), (-19, 2.4), (-47, -2.3), (-80, 2.5)):
        level.entity("Mushroom", at(path_x(z) + side, z), 40, "model @models/mushroom.glb", "tags mushroom")
    level.write("wood")


if __name__ == "__main__":
    pictures()
    print(f"mushroom: {mushroom().save(HERE / 'models' / 'mushroom.glb')} triangles")
    level()
