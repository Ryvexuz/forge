#!/usr/bin/env python3
"""Writes the models and the level of this example. Run it again after changing a script or the mind, because the
level holds sizes and hashes. It uses the tools of the Foundry beside it. Everything stands on y = 0, and -Z is ahead.
The watchman and the thief are from make_people.py.
"""

import math
import sys
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))
sys.path.insert(0, str(HERE.parent / "wood"))
sys.path.insert(0, str(HERE.parents[4] / "platform/materials/ready"))

import levelfile  # noqa: E402
import make_plants  # noqa: E402
import yard_buildings  # noqa: E402
from building import bring, instance  # noqa: E402
from shapes import Look, Model  # noqa: E402
from yard_buildings import BRICK, COPING, IRON, STONE, WOOD, block, damp, near, splashed  # noqa: E402

levelfile.HERE = HERE

GOLD = Look("gold", (0.95, 0.68, 0.22), 0.25, 1.0)
LAMP = Look("lamp", (1.0, 0.85, 0.6), 0.3, glow=(1.0, 0.72, 0.36), strength=6)
PEBBLE = Look("pebble", (0.36, 0.35, 0.33), 0.85)

YARD = 40  # metres along each side
LAND = 96  # and of the ground with what is outside of the walls
TOWN = (0, 1.6, -43)  # where it stands


def pillar(m, x, tall, wide):
    block(m, (x, tall / 2, 0), (wide, tall, wide), STONE, 0.03, "xXYzZ", dirt=splashed)
    block(m, (x, 0.2, 0), (wide + 0.12, 0.4, wide + 0.12), STONE, 0.04, "xXYzZ", dirt=splashed)
    block(m, (x, tall + 0.05, 0), (wide + 0.14, 0.12, wide + 0.14), COPING, 0.025, dirt=lambda x, y, z: 0.25)


def wall():
    m = Model()
    m.node("wall")
    block(m, (0, 1.4, 0), (8, 2.8, 0.4), BRICK, 0.01, "xXYzZ", 0, splashed)
    block(m, (0, 0.17, 0), (8, 0.34, 0.5), STONE, 0.03, "xXYzZ", dirt=splashed)
    # Slabs that throw off the rain, not all quite alike.
    for n in range(8):
        lift = 0.006 * math.sin(n * 2.4)
        block(m, (n - 3.5, 2.86 + lift, lift), (0.985, 0.12, 0.58), COPING, 0.02, dirt=lambda x, y, z: 0.3 * near(abs(z), 0.2))
    for x in (-3.76, 0.24):
        pillar(m, x, 2.9, 0.48)
    return m


def pier():
    """Where a wall ends, at corners and beside the gate."""
    m = Model()
    m.node("pier")
    pillar(m, 0, 3.1, 0.64)
    block(m, (0, 3.26, 0), (0.5, 0.16, 0.5), COPING, 0.05)
    m.ball((0, 3.54, 0), 0.22, COPING, 32, 18)
    return m


def crate():
    m = Model()
    m.node("crate")
    # Boards on all sides, and a lid. They are as wide as those of the material, so that its joints are theirs.
    for n in range(8):
        y = 0.09 + 0.18 * n
        out = 0.006 * (n * 5 % 3)
        block(m, (0, y, 0), (1.9 + out, 0.174, 1.42 + out), WOOD, 0.012, rim=0.03, dirt=damp, cell=0.6)
    for n in range(8):
        block(m, (0, 1.455, -0.63 + 0.18 * n), (1.94, 0.05, 0.174), WOOD, 0.012, rim=0.03, cell=0.6)
    for x in (-0.95, 0.95):
        for y in (0.05, 1.45):
            block(m, (x, y, 0), (0.1, 0.1, 1.5), IRON, 0.01, rim=0.02, dirt=damp)
        for z in (-0.7, 0.7):
            block(m, (x, 0.75, z), (0.1, 1.5, 0.1), IRON, 0.01, rim=0.02, dirt=damp)
    return m


def post():
    m = Model()
    m.node("post")
    block(m, (0, 0.15, 0), (0.4, 0.3, 0.4), COPING, 0.03, "xXYzZ", dirt=splashed)
    m.cylinder((0, 0.3, 0), (0, 0.42, 0), 0.09, IRON, 12, 0.055)
    m.cylinder((0, 0.25, 0), (0, 2.7, 0), 0.05, IRON, 12)
    # Thin under the lamp, so that it does not stand in its own shadow.
    m.cylinder((0, 2.7, 0), (0, 2.9, 0), 0.02, IRON, 12)
    m.box((0, 3.05, 0), (0.26, 0.3, 0.26), LAMP, 0.02)
    for x in (-0.14, 0.14):
        for z in (-0.14, 0.14):
            m.box((x, 3.05, z), (0.03, 0.34, 0.03), IRON, 0.004)
    for side in (-0.14, 0.14):
        m.box((side, 2.89, 0), (0.03, 0.03, 0.31), IRON, 0.004)
        m.box((0, 2.89, side), (0.25, 0.03, 0.03), IRON, 0.004)
    m.box((0, 3.24, 0), (0.36, 0.06, 0.36), IRON, 0.01)
    return m


def chest():
    m = Model()
    m.node("chest")
    block(m, (0, 0.25, 0), (0.8, 0.5, 0.5), WOOD, 0.02, rim=0.03, dirt=lambda x, y, z: near(y, 0.08), cell=0.2)
    m.box((0, 0.56, 0), (0.84, 0.12, 0.54), GOLD, 0.02)
    for x in (-0.3, 0.3):
        m.box((x, 0.27, 0), (0.07, 0.54, 0.54), GOLD, 0.01)
    m.box((0, 0.46, 0.27), (0.12, 0.14, 0.04), GOLD, 0.01)
    return m


def pebble():
    m = Model()
    m.node("pebble")
    m.box((0, 0, 0), (0.09, 0.07, 0.1), PEBBLE, 0.02)
    return m


def hump(x, z, seed):
    """Soft bumps without a pattern, from -1 to 1."""
    return (math.sin(x * 0.31 + seed) * math.sin(z * 0.37 + seed * 2.3) * 0.5
            + math.sin(x * 0.83 - z * 0.71 + seed * 0.7) * 0.3 + math.sin(x * 1.9 + z * 1.6 + seed) * 0.2)


def smooth(low, high, x):
    x = max(0.0, min(1.0, (x - low) / (high - low)))
    return x * x * (3 - 2 * x)


WALLS = [(-19, -20, -19, 20), (19, -20, 19, 20), (-20, -19, 20, -19), (-20, 19, -4, 19), (4, 19, 20, 19),
         (-6, -9, -6, -1), (6, -9, 6, -1)]


def from_wall(x, z):
    return min(math.hypot(x - max(x0, min(x1, x)), z - max(z0, min(z1, z))) for x0, z0, x1, z1 in WALLS)


def mix(x, z):
    """How much of gravel, paving, soil and moss there is at a place."""
    inside = max(abs(x), abs(z)) < 19
    # A paved way from the gate to the chest, and a place around that. Some slabs are gone.
    way = abs(x) - 1.6 if -3 < z < 34 else 9
    # Carts have worn two ruts from the gate to the store and to the shed.
    line = 7.6 * smooth(12, -8, z) if x > 0 else -9.5 * smooth(13, -10, z)
    ruts = smooth(0.36, 0.1, abs(abs(x - line) - 0.8) + 0.14 * hump(x * 2, z * 2, 5)) if -13 < z < 17 else 0
    paved = smooth(0.45, -0.45, min(way, math.hypot(x, z + 3) - 4.2) + 0.5 * hump(x * 1.7, z * 1.7, 4))
    wall = from_wall(x, z)
    soil = smooth(2.6, 0.5, wall + 0.9 * hump(x, z, 1)) if inside else smooth(-0.2, 0.6, hump(x, z, 6))
    soil = max(soil, smooth(0.45, 0.8, hump(x * 0.8, z * 0.8, 9)), 0.85 * ruts)
    moss = smooth(0.0, 0.7, hump(x * 1.3, z * 1.3, 2) + (0.35 * near(wall, 0.8) - 0.15 if inside else 0.9))
    left, out = 1.0, []
    for share in (paved, moss * (0.9 if not inside else soil), soil):
        out.append(left * share)
        left -= out[-1]
    # Each kind of ground costs its pictures, so there is none of it where nobody would see it.
    shares = [max(s - 0.08, 0.0) for s in (left, out[0], out[2], out[1])]
    return [s / sum(shares) for s in shares]


def ground():
    """Flat where the game is, and banks around that, but for where the town stands."""
    count = 64  # as many as one tile of the ground has: with a second one it takes 6 ms more on a small GPU
    lines = [f"size {LAND}", "height-scale 1", "surface Gravel", f"heights {count + 1} {count + 1}"]
    for row in range(count + 1):
        line = []
        for column in range(count + 1):
            x, z = (LAND * n / count - LAND / 2 for n in (column, row))
            far = max(abs(x) - 22, abs(z) - 28, 0)
            bank = 2.6 + 1.4 * hump(x, z, 3) + 0.25 * hump(x * 2.7, z * 2.7, 7)
            bank += (TOWN[1] - bank) * smooth(-30, -36, z)
            line.append(levelfile.num(round(smooth(0, 18, far) * bank, 2)))
        lines.append(f"row {row} " + " ".join(line))
    for layer in ("gravel", "paving", "soil", "moss"):
        lines.append(f"layer {layer.capitalize()} material @materials/{layer}.bsmat friction 0.9")
    count = 160
    lines.append(f"mix {count + 1} {count + 1}")
    for row in range(count + 1):
        line = []
        for column in range(count + 1):
            shares = [round(255 * s) for s in mix(*(LAND * n / count - LAND / 2 for n in (column, row)))]
            most = shares.index(max(shares))
            shares[most] += 255 - sum(shares)
            line.append("".join(f"{s:02x}" for s in shares))
        lines.append(f"mix-row {row} " + "".join(line))
    # Trees stand on the banks, and not in the houses.
    lines += [f"clear {x} {TOWN[2]} radius 7" for x in range(-44, 45, 8)]
    trees = "slope 0 45 heights 0.6 20 groups 26 0.3 sink 0.15"
    lines += [f"plant pine model @models/pine.glb every 13 size 0.7 1.1 {trees} color 0.5 0.46 0.5 varied 0.2 sway 0.6 reach 200 no-shadows"]
    lines.append("plant grass on Moss every 0.07 size 0.05 0.17 groups 0.7 0.5 color 0.15 0.20 0.07 reach 25")
    # What the wind brings and boots leave.
    lines += ["plant pebbles model @models/pebbles.glb on Gravel every 1.4 size 0.7 1.5 groups 4 0.35 leans 1 varied 0.25 reach 16 no-shadows",
              "plant sticks model @models/sticks.glb on Soil every 1.7 size 0.6 1.1 groups 5 0.4 leans 1 varied 0.25 reach 17 no-shadows",
              "plant leaves model @models/litter.glb on Soil every 1.3 size 0.6 1.1 groups 4 0.35 leans 1 color 0.8 0.8 0.85 varied 0.35 reach 17 no-shadows",
              "plant cushion model @models/cushion.glb on Moss every 1.5 size 0.5 1.1 groups 5 0.5 leans 1 varied 0.2 reach 20 no-shadows"]
    return lines


# What people left standing: the prop, its place, how it is turned, and the box around it where it is in the way.
PROPS = [
    # Beside the west wall, under the eyes of the watchman there.
    ("wine_barrel", (-18.1, 0, 5.2), 20, (0.7, 0.87, 0.7)), ("wine_barrel", (-18.0, 0, 6.1), 130, (0.7, 0.87, 0.7)),
    ("wine_barrel", (-17.3, 0.37, 5.3), (90, 35, 0), None), ("wooden_bucket", (-17.5, 0, 7.1), 60, None), ("wooden_broom", (-18.38, 0, 4.2), (-14, 90, 0), None),
    # In the corner on the left of the gate.
    ("wooden_crate", (-5.4, 0, 18.1), 95, (0.53, 0.46, 1.17)), ("wooden_crate", (-5.6, 0.46, 18.15), 84, None), ("metal_jug", (-5.1, 0.92, 18.1), 40, None),
    ("wicker_basket", (-6.75, 0, 17.8), 25, None), ("wooden_bucket", (-7.4, 0, 18.2), 150, None),
    # Beside the east wall.
    ("wooden_ladder", (17.9, 0, -5.2), 75, (0.5, 1.33, 0.96)), ("axe", (18.42, 0, -3.9), (17, 90, 0), None), ("wooden_crate", (18.1, 0, -6.6), 4, (0.53, 0.46, 1.17)),
    ("wine_barrel", (18.0, 0, -7.8), 200, (0.7, 0.87, 0.7)), ("wooden_bucket", (17.3, 0, -7.3), 10, None),
    # Where the watch rests, at a lamp and at the wall behind the chest.
    ("wooden_stool", (9.7, 0, 2.9), 30, None), ("metal_jug", (9.25, 0, 3.1), 200, None), ("wicker_basket", (10.1, 0, 2.2), 70, None),
    ("wooden_stool", (-1.9, 0, -7.6), 10, None), ("wooden_crate", (1.2, 0, -17.9), 88, (0.53, 0.46, 1.17)), ("wine_barrel", (2.6, 0, -18.1), 70, (0.7, 0.87, 0.7)),
    ("wooden_broom", (3.3, 0, -18.38), (-13, 0, 0), None),
]


def level(looks):
    level = levelfile.Level("Night watch")
    level.world += ["size 100 30 100", "gravity 0 -9.81 0", "sky-top 0.008 0.014 0.04", "sky-horizon 0.03 0.042 0.08",
                    "sky-ambient 0.5", "bounce 1", "mirrors 1", "sun -0.4 -0.7 0.35 color 0.5 0.66 1 intensity 0.3 shadows",
                    "mist 0.015 height 6", "look natural adapt 0.2 even 0.1 0.15",
                    "navigation radius 0.45 height 1.8 climb 0.3 slope 45"]
    e = level.entity
    level.terrain = ground()
    stone = 'material @materials/stones.bsmat on "stone" material @materials/coping.bsmat on "coping"'
    wood = 'material @materials/crates.bsmat on "wood" material @materials/iron.bsmat on "iron"'
    level.prefab("wall", ("Wall", [f'model @models/wall.glb material @materials/bricks.bsmat on "brick" {stone}',
                                   "collider box 8 2.9 0.4 static offset 0 1.45 0"]))
    level.prefab("crate", ("Crate", [f"model @models/crate.glb {wood}", "collider box 2 1.5 1.5 static offset 0 0.75 0"]))
    level.prefab("post", ("Lamp post", [
        'model @models/post.glb material @materials/iron.bsmat on "iron" material @materials/coping.bsmat on "coping"',
        "collider box 0.2 3 0.2 static offset 0 1.5 0"]),
        ("Lamp", 1, ["position 0 3.16 0", "light point 11 color 1 0.72 0.4 intensity 36 size 0.45 shadows"]))
    level.prefab("watchman", ("Watchman", [
        "model @models/guard.glb graph @models/guard_moves.bsanim",
        "collider capsule 0.36 1.8 character 80 friction 0 bounce 0 offset 0 0.9 0",
        "walker speed 2", "mind @minds/watchman.bsmind", "senses sight 13 angle 110 near 1.2 notice 0.7 remember 10 of thief",
        "script @scripts/watchman.luau", "tags watchman"]),
        ("Torch", 1, ['parent-joint "lamp"', "position 0 0 -0.17", "rotation-degrees -4 0 0",
                      "light spot 14 9 24 color 1 0.88 0.66 intensity 180 shadows"]))
    level.prefab("pebble", ("Pebble", ["model @models/pebble.glb", "collider sphere 0.05 dynamic 0.1 friction 0.9 bounce 0.2",
                                       "script @scripts/pebble.luau"]))
    edge = YARD / 2 - 1
    for x in range(-16, 17, 8):
        e("Wall", (x, 0, -edge), copy="wall")
        # The gate is in the middle of the near side.
        if x:
            e("Wall", (x, 0, edge), copy="wall")
        e("Wall", (-edge, 0, x), 90, copy="wall")
        e("Wall", (edge, 0, x), 90, copy="wall")
    for x, z, turn in ((-6, -5, 90), (6, -5, 90)):
        e("Wall", (x, 0, z), turn, copy="wall")
    for x, z, turn in ((-1.5, 9, 0), (3, 12.5, 90), (-11, 10, 20), (11.5, 11, 80), (-12, -1, 95), (12, -2, 10), (2, -10, 0),
                       (-9, -13, 60), (17, -10.6, 100), (-2.5, 3, 90), (-14, 15, 45)):
        e("Crate", (x, 0, z), turn, copy="crate")
    for x, z in ((-9, 6), (9, 2), (0, -7), (5, 16)):
        e("Lamp post", (x, 0, z), copy="post")
    # What is built, and what lies ready there, each with the box that bodies run into.
    worn = {look: f'material @materials/{name}.bsmat on "{look}"' for look, name in dict(
        brick="bricks", stone="stones", coping="coping", plaster="plaster", tile="roof", wood="crates", timber="timber", wood_up="boards_up", timber_up="timber_up",
        iron="iron", bark="bark").items()}

    def built(name, at, turn, size=None, middle=None):
        solid = [f"collider box {levelfile.nums(*size)} static offset {levelfile.nums(*middle)}"] if size else []
        e(name.capitalize(), at, turn, " ".join([f"model @models/{name}.glb", *(worn[look] for look in looks[name] if look in worn)]), *solid)
    built("store", (12.2, 0, -15.8), 0, (9.1, 5.4, 5.1), (0, 2.7, 0))
    built("house", (16.5, 0, 3), -90, (4.3, 4.8, 3.5), (0, 2.4, 0))
    built("shed", (-13.6, 0, -17.1), 0)
    built("firewood", (-15.6, 0, -17.7), 0, (2.1, 1.3, 0.5), (0, 0.65, 0))
    built("sacks", (-12.6, 0, -17.6), 0, (1.6, 0.6, 1.2), (0.3, 0.3, 0.3))
    built("sacks", (14.6, 0.12, -12.75), 90)
    built("cart", (-7.6, 0, 8.4), 145, (1.8, 1.4, 2.4), (0, 0.7, 0))
    built("pump", (5.4, 0, 5.6), -25, (1.8, 1.2, 1.4), (0, 0.6, -0.2))
    built("town", TOWN, 0)
    e("Lamp of the store", (11.0, 2.6, -12.7), 0, "light point 9 color 1 0.7 0.38 intensity 16")
    e("Lantern of the shed", (-13.55, 1.85, -15.45), 0, "light point 6 color 1 0.68 0.35 intensity 7")
    e("Light from the house", (14.3, 1.8, 4.2), 0, "light point 5 color 1 0.66 0.32 intensity 5")
    e("Chest", (0, 0, -3), 0, 'model @models/chest.glb material @materials/crates.bsmat on "wood"', "light point 3 color 1 0.75 0.3 intensity 2")
    for x, z, turn in ((0, -8, 180), (-12, 4, 90), (12, 6, -90)):
        e("Watchman", (x, 0, z), turn, copy="watchman")
    e("Thief", (0, 0, 19.5), 0, "model @models/burglar.glb graph @models/burglar_moves.bsanim",
      "collider capsule 0.36 1.8 character 70 friction 0 bounce 0 offset 0 0.9 0", "script @scripts/thief.luau", "tags thief")
    e("Camera", (0, 3, 24), 0, "camera fov 60 near 0.1 far 200 active", "script @scripts/camera.luau")
    for x, z in ((-19, -19), (19, -19), (-19, 19), (19, 19), (-4.25, 19), (4.25, 19), (-6, -8.75), (6, -8.75)):
        e("Pier", (x, 0, z), 0, f"model @models/pier.glb {stone}")
    for prop, at, turn, box in PROPS:
        solid = [f"collider box {levelfile.nums(*box)} static offset 0 {levelfile.num(box[1] / 2)} 0"] if box else []
        e(prop.replace("_", " ").capitalize(), at, turn, f"model @props/{prop}.glb", *solid)
    level.write("yard")


def main():
    materials = HERE / "materials"
    bring(materials, "gravel", "paving", "soil", "moss", "bricks", "stones", "concrete", "planks", "metal", "roof", "plaster", "bark")
    instance(materials, "coping", "concrete", tint=[1.15, 1.08, 0.92], dirt=0.5)
    instance(materials, "crates", "planks", moves=1, scale=1.2, tint=[1.15, 0.95, 0.75], foot=0.35)
    instance(materials, "timber", "planks", moves=1, scale=1.6, tint=[0.55, 0.47, 0.42], foot=0.2)
    instance(materials, "timber_up", "planks", moves=1, turn=1, scale=1.6, tint=[0.55, 0.47, 0.42], foot=0.2)
    instance(materials, "boards_up", "planks", moves=1, turn=1, scale=1.2, tint=[1.0, 0.82, 0.64], foot=0.35)
    instance(materials, "iron", "metal", scale=0.6, tint=[0.05, 0.055, 0.06], wear=0.6)
    for make in (wall, pier, crate, post, chest, pebble):
        print(f"{make.__name__}: {make().save(HERE / 'models' / f'{make.__name__}.glb')} triangles")
    looks = {}
    for make in yard_buildings.ALL:
        made = make()
        looks[make.__name__] = list(made.looks)
        print(f"{make.__name__}: {made.save(HERE / 'models' / f'{make.__name__}.glb')} triangles")
    for name, plant in dict(pebbles=make_plants.pebbles(4), sticks=make_plants.sticks(7), litter=make_plants.litter(5), cushion=make_plants.cushion(3)).items():
        print(f"{name}: {plant.save(HERE / 'models' / f'{name}.glb')} triangles")
    level(looks)


if __name__ == "__main__":
    main()
