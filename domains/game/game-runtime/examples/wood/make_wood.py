#!/usr/bin/env python3
"""Writes the ground, the mushroom and the level of this example. Run it again after changing the script or a plant,
because the level holds sizes and hashes. Needs numpy and Pillow, and uses the tools of the Foundry beside it.
"""

import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))
sys.path.insert(0, str(HERE.parents[4] / "platform/materials/ready"))

import levelfile  # noqa: E402
import make_materials  # noqa: E402
from building import bring, bring_touch  # noqa: E402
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
DAMP = noise(6, 110)
# Somebody sat here not long ago.
CAMP = 13.4, 38.0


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
    """Of the forest floor, grass, the path and moss, in bytes."""
    path = np.clip(1.6 - off_path(x, z) / 1.6 + 0.4 * BANKS(x, z), 0, 1)
    # Feet have worn the grass off around the fire.
    path = np.maximum(path, np.clip(1.5 - np.hypot(x - CAMP[0], z - CAMP[1]) / 2 + 0.5 * BANKS(x, z), 0, 0.9))
    glade = np.clip(0.5 + 2.2 * (GLADES(x, z) + 0.35 * BANKS(x, z)) + 0.9 * np.exp(-(off_path(x, z) / 9) ** 2), 0, 1)
    grass = (1 - path) * glade
    floor = 1 - path - grass
    moss = floor * np.clip(2.2 * (DAMP(x, z) + 0.4 * BANKS(x, z)) - 0.5, 0, 0.6)
    out = np.stack([floor - moss, grass, path, moss], -1)
    whole = np.floor(out * 255).astype(int)
    whole[..., 0] += 255 - whole.sum(-1)
    return whole


def mushroom():
    m = Model()
    m.node("mushroom")
    stem, cap = Look("stem", (0.85, 0.78, 0.64), 0.8), Look("cap", (0.42, 0.18, 0.07), 0.45)
    m.lathe([(0.0, -0.05), (0.035, -0.05), (0.045, 0.02), (0.028, 0.07), (0.026, 0.13), (0.0, 0.13)], stem, 14)
    m.lathe([(0.0, 0.115), (0.075, 0.105), (0.1, 0.115), (0.098, 0.14), (0.07, 0.175), (0.035, 0.192), (0.0, 0.197)], cap, 20)
    return m


# Metres of the pictures of each ground, metres from its lowest to its highest, and its colour. Moss is ready-made and
# flat. The turf is as green as the grass on it, so that a meadow stays one where its blades end.
GROUND = {"litter": (1.6, 0.013, "0.68 0.8 1"), "turf": (2.4, 0.01, "0.6 0.72 0.4"), "path": (2.0, 0.012, "0.9 0.9 0.9"),
          "moss": (1.0, 0, "0.75 0.8 0.7")}


def materials():
    folder = HERE / "materials"
    bring(folder, "moss")
    bring_touch(folder, *make_materials.EARTH, *make_materials.SOFT)
    for name, (wide, deep, _) in GROUND.items():
        if name != "moss":
            touch = make_materials.EARTH if name == "path" else make_materials.SOFT
            make_materials.material(f"{name}_ground", ([wide, wide], [1, 1], "loose", 0.0, 0.14, [1, 1, 1], 0.0, [0.05, 0.035, 0.022], 0.0, 0.6, touch),
                                    deep, folder)


# What is where around the middle of the camp, how high and how turned.
PROPS = [("stone_fire_pit", 0, 0, -0.05, 0), ("wooden_stool", 1.35, 0.7, 0, 40), ("wooden_stool", -1.2, 0.95, 0, 200), ("wicker_basket", 1.75, -0.35, 0, 15),
         ("wooden_bucket", -1.6, -0.5, 0, 80), ("metal_jug", 1.1, -0.95, 0, 120), ("axe", -0.45, -1.5, 0.03, (0, 0, 90))]


PLANTS = """
plant ash_a model @models/ash_a.glb on Turf every 11 size 0.8 1.35 slope 0 32 groups 60 0.35 sink 0.3 varied 0.2 sway 1 reach 900 solid 0.16 4
plant ash_b model @models/ash_b.glb on Turf every 12 size 0.8 1.35 slope 0 32 groups 45 0.45 sink 0.3 varied 0.2 sway 1 reach 900 solid 0.17 4
plant ash_c model @models/ash_c.glb on Turf every 14 size 0.75 1.3 slope 0 34 groups 50 0.45 sink 0.3 varied 0.2 sway 1 reach 900 solid 0.15 4
plant fir_a model @models/fir_a.glb on Litter every 10 size 0.8 1.25 slope 0 38 groups 80 0.25 sink 0.1 varied 0.2 sway 0.6 reach 900 solid 0.2 6
plant fir_b model @models/fir_b.glb on Litter every 11 size 0.75 1.2 slope 0 38 groups 60 0.3 sink 0.1 varied 0.2 sway 0.6 reach 900 solid 0.2 6
plant fir_c model @models/fir_c.glb on Litter every 14 size 0.7 1.2 slope 0 38 groups 40 0.3 sink 0.1 varied 0.2 sway 0.7 reach 900 solid 0.2 6
plant pine_a model @models/pine_a.glb on Litter every 15 size 0.8 1.2 slope 0 38 groups 70 0.45 sink 0.1 varied 0.2 sway 0.7 reach 900 solid 0.2 6
plant pine_c model @models/pine_c.glb every 28 size 0.8 1.2 slope 0 38 groups 50 0.4 sink 0.1 varied 0.2 sway 0.7 reach 900 solid 0.2 6
plant fir_small_a model @models/fir_small_a.glb on Litter every 8 size 0.2 0.95 slope 0 38 groups 25 0.5 sink 0.05 varied 0.2 sway 0.6 reach 500 solid 0.08 3
plant fir_small_b model @models/fir_small_b.glb every 13 size 0.3 0.9 slope 0 38 groups 22 0.55 sink 0.05 varied 0.2 sway 0.6 reach 500 solid 0.08 3
plant shrub_a model @models/shrub_a.glb on Turf every 4.5 size 0.8 1.6 slope 0 35 groups 14 0.65 sink 0.05 color 1.3 1.45 1.1 varied 0.25 sway 0.6 reach 220
plant shrub_b model @models/shrub_b.glb on Turf every 5 size 0.7 1.5 slope 0 35 groups 17 0.65 sink 0.05 color 1.3 1.45 1.1 varied 0.25 sway 0.6 reach 200
plant fern model @models/fern_wide.glb on Litter every 2 size 0.7 1.4 slope 0 40 groups 9 0.5 leans 0.7 varied 0.25 sway 0.5 reach 90
plant fern_low model @models/fern_low.glb on Litter every 1.6 size 0.6 1.2 slope 0 40 groups 7 0.6 leans 0.8 varied 0.25 sway 0.4 reach 60
plant nettles model @models/nettles.glb on Turf every 4 size 0.8 1.5 slope 0 34 groups 10 0.75 leans 0.3 varied 0.2 sway 0.7 reach 90
plant flower model @models/flower.glb on Turf every 0.7 size 0.8 1.4 slope 0 30 groups 6 0.65 leans 0.3 varied 0.1 sway 0.6 reach 45 no-shadows
plant stone_low model @models/stone_low.glb every 27 size 0.35 1.3 slope 0 50 leans 0.8 varied 0.2 reach 400 solid 0.8 0.7
plant stone_high model @models/stone_high.glb every 34 size 0.3 1.2 slope 0 50 leans 0.6 varied 0.2 reach 400 solid 0.8 1
plant stone_small model @models/stone_small.glb every 11 size 0.4 1.5 slope 0 50 groups 18 0.4 leans 0.8 varied 0.2 reach 120
plant stump model @models/stump.glb on Litter every 19 size 0.7 1.2 slope 0 32 leans 0.8 varied 0.2 reach 200 solid 0.4 0.4
plant trunk model @models/trunk.glb on Litter every 21 size 0.9 2.2 slope 0 28 leans 1 varied 0.25 reach 200
plant roots model @models/roots.glb on Litter every 6 size 0.7 1.4 slope 0 38 leans 1 varied 0.2 reach 70
plant litter model @models/litter.glb on Litter every 0.8 size 0.7 1.2 slope 0 45 groups 5 0.25 leans 1 color 0.8 0.86 0.95 varied 0.35 reach 24 no-shadows
plant twigs model @models/twigs.glb on Litter every 3.2 size 0.5 1.1 slope 0 38 leans 1 varied 0.3 reach 60
plant cones model @models/cones.glb on Litter every 1.6 size 0.8 1.3 slope 0 38 groups 8 0.5 leans 1 varied 0.25 reach 18 no-shadows
plant sticks model @models/sticks.glb on Litter every 1.7 size 0.6 1.2 slope 0 42 groups 6 0.35 leans 1 varied 0.3 reach 18 no-shadows
plant cushion model @models/cushion.glb on Moss every 1.4 size 0.6 1.7 slope 0 48 groups 4 0.3 leans 1 varied 0.2 reach 25 no-shadows
plant pebbles model @models/pebbles.glb on Path every 0.9 size 0.6 1.5 slope 0 45 groups 5 0.3 leans 1 varied 0.25 reach 18 no-shadows
plant path_leaves model @models/litter.glb on Path every 1.5 size 0.6 1.1 slope 0 45 groups 6 0.45 leans 1 color 0.8 0.86 0.95 varied 0.35 reach 18 no-shadows
plant path_sticks model @models/sticks.glb on Path every 2.2 size 0.5 1 slope 0 45 groups 7 0.4 leans 1 varied 0.3 reach 18 no-shadows
plant turf_stones model @models/stone_small.glb on Turf every 3 size 0.1 0.4 slope 0 50 groups 9 0.6 leans 0.8 varied 0.3 reach 30 no-shadows
plant grass on Turf every 0.1 size 0.12 0.42 slope 0 45 color 0.2 0.3 0.07 varied 0.45 sway 1 reach 90
"""


# How thick, how tall and how heavy what lies there is.
FELLED = [("ash_a", 0.17, 7, 400), ("ash_b", 0.17, 9, 500), ("ash_c", 0.16, 6.5, 400), ("fir_a", 0.14, 14, 700), ("fir_b", 0.14, 11, 500),
          ("fir_c", 0.13, 11, 400), ("pine_a", 0.14, 15, 800), ("pine_c", 0.13, 13, 600),
          ("fir_small_a", 0.05, 6, 60), ("fir_small_b", 0.05, 5, 50)]


def level():
    level = levelfile.Level("A walk in the wood")
    level.world = [f"size {SIZE} 120 {SIZE}", "gravity 0 -9.81 0", "wind 2.6 0 1.4",
                   "sky-top 0.12 0.28 0.62", "sky-horizon 0.62 0.72 0.82", "sky-ambient 0.3", "sky-air 1.5 clouds 0.15 ice 0.3", "bounce 1",
                   "sun -0.55 -0.62 0.42 color 1 1 1 intensity 3 shadows",
                   "mist 0.003 height 6", "look natural adapt 0.6 even 0.1 0.15",
                   "navigation radius 0.4 height 1.8 climb 0.4 slope 45"]
    points = np.linspace(-SIZE / 2, SIZE / 2, HEIGHTS)
    ground = [f"size {SIZE}", "height-scale 1", "surface Grass", f"heights {HEIGHTS} {HEIGHTS}"]
    for i, z in enumerate(points):
        ground.append(f"row {i} " + " ".join(levelfile.num(round(h, 2)) for h in height(points, np.full(HEIGHTS, z))))
    for name, (_, _, color) in GROUND.items():
        file = name if name == "moss" else f"{name}_ground"
        ground.append(f"layer {name.capitalize()} color {color} material @materials/{file}.bsmat")
    ground += PLANTS.strip().splitlines()
    ground.append(f"clear {CAMP[0]} {CAMP[1]} radius 1.7")
    points = np.linspace(-SIZE / 2, SIZE / 2, MIX)
    ground.append(f"mix {MIX} {MIX}")
    for i, z in enumerate(points):
        ground.append(f"mix-row {i} {bytes(shares(points, np.full(MIX, z)).ravel().tolist()).hex()}")
    level.terrain = ground

    # What a felled tree is until it lies there.
    for name, thick, tall, mass in FELLED:
        level.prefab(f"felled_{name}", (name.split("_")[0].capitalize(), [
            f"model @models/{name}.glb", f"collider capsule {thick} {tall} dynamic {mass} offset 0 {tall / 2 + 0.1} 0"]))

    begin = 60.0
    at = lambda x, z, up=0.0: (float(x), float(height(x, z)) + up, float(z))
    level.entity("Walker", at(path_x(begin), begin, 1.0), 0, "collider capsule 0.35 1.8 character 75 friction 0 bounce 0",
                 "script @scripts/walker.luau")
    level.entity("Eyes", at(path_x(begin), begin, 1.7), 0, "camera fov 65 near 0.08 far 1200 active")
    for z, side in ((42, 2.2), (14, -2.6), (-19, 2.4), (-47, -2.3), (-80, 2.5)):
        level.entity("Mushroom", at(path_x(z) + side, z), 40, "model @models/mushroom.glb", "tags mushroom")
    for prop, x, z, up, turn in PROPS:
        solid = ["collider box 1.4 0.35 1.4 static offset 0 0.17 0"] if prop == "stone_fire_pit" else []
        level.entity(prop.replace("_", " ").capitalize(), at(CAMP[0] + x, CAMP[1] + z, up), turn, f"model @props/{prop}.glb", *solid)
    level.write("wood")


if __name__ == "__main__":
    materials()
    print(f"mushroom: {mushroom().save(HERE / 'models' / 'mushroom.glb')} triangles")
    level()
