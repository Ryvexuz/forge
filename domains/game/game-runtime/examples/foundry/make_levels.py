#!/usr/bin/env python3
"""Writes the three levels: menu, day and night. Metres; -Z is north.

    python3 make_levels.py

Run it again after any file of the project has changed, because levels hold sizes and hashes.
"""

import json
import math
import random
import sys

from levelfile import HERE, Level, nums

sys.path.insert(0, str(HERE.parents[4] / "platform/materials/ready"))

from building import bring, instance  # noqa: E402

HALF_X, HALF_Z = 14, 12      # the inner wall
YARD_X, YARD_Z = 28, 24      # the high wall around the yard
WARM = "color 1 0.62 0.30"
# Which ready-made materials the brick and the concrete of a model wear.
BRICK, CONCRETE = 'material @materials/sooted_bricks.bsmat on "sooted brick"', 'material @materials/grey.bsmat on "concrete"'


def materials():
    folder = HERE / "materials"
    folder.mkdir(exist_ok=True)
    bring(folder, "stones", "gravel", "bricks", "concrete")
    instance(folder, "setts", "stones", tint=[0.6, 0.55, 0.5], scale=0.65)
    instance(folder, "cinders", "gravel", tint=[0.45, 0.42, 0.42], scale=1.6)
    instance(folder, "sooted_bricks", "bricks", tint=[0.95, 0.72, 0.62], dirt=0.5, foot=0.9)
    instance(folder, "grey", "concrete", tint=[0.72, 0.66, 0.58], dirt=0.5, foot=0.45)
    fire_materials(folder)


def fire_materials(folder):
    """The coal in the furnace and the brick around it. `heat` goes from 0 to 1, and scripts/furnace.luau sets it."""
    heat = {"name": "heat", "type": "number", "value": 0.7, "range": [0, 1], "about": "How hot the fire is"}
    coals = {
        "format": "material", "version": 1,
        "parameters": [heat, {"name": "strength", "type": "number", "value": 2.2, "range": [0, 40], "about": "How bright it is at its hottest"}],
        "nodes": [
            {"id": 1, "kind": "parameter", "at": [-1000, 0], "set": {"name": "heat"}},
            {"id": 2, "kind": "parameter", "at": [-1000, 132], "set": {"name": "strength"}},
            {"id": 3, "kind": "position", "at": [-1500, 264], "set": {"in": "model"}},
            {"id": 4, "kind": "time", "at": [-1500, 396], "set": {"speed": 0.07}},
            {"id": 5, "kind": "add", "at": [-1250, 264], "in": {"a": "3", "b": "4"}},
            {"id": 6, "kind": "noise", "name": "Where It Burns", "at": [-1000, 264], "set": {"scale": 2.4, "detail": 3, "style": "gradient"}, "in": {"position": "5"}},
            {"id": 7, "kind": "noise", "name": "Grain", "at": [-1000, 396], "set": {"scale": 14, "detail": 2, "style": "gradient"}, "in": {"position": "3"}},
            {"id": 8, "kind": "code", "name": "Embers", "at": [-500, 0], "set": {
                "takes": "heat number, strength number, burns number, grain number", "gives": "color",
                "code": "let under = 0.5 - 0.5 * at.normal.y;\n"
                        "let breath = 0.06 * sin(at.seconds * 2.3 + burns * 14.0);\n"
                        "let t = clamp(heat * 1.15 + (burns - 0.5) * 2.4 + (grain - 0.5) * 1.1 + under * 0.4 + breath - 0.55, 0.0, 1.2);\n"
                        "let alive = mix(0.12, 1.0, smoothstep(0.0, 0.2, heat));\n"
                        "return vec4<f32>(vec3<f32>(1.0, 0.035 + 0.36 * t * t, 0.002 + 0.09 * t * t * t) * (strength * alive * t * t * (0.25 + 0.75 * t)), 1.0);"},
             "in": {"heat": "1", "strength": "2", "burns": "6", "grain": "7"}},
            {"id": 9, "kind": "code", "name": "Ash", "at": [-500, 264], "set": {
                "takes": "heat number, burns number, grain number", "gives": "color",
                "code": "let ash = smoothstep(0.35, 0.95, at.normal.y) * smoothstep(0.42, 0.62, grain) * (1.0 - 0.4 * heat);\n"
                        "return vec4<f32>(mix(vec3<f32>(0.022, 0.021, 0.022), vec3<f32>(0.10, 0.092, 0.088), ash), 1.0);"},
             "in": {"heat": "1", "burns": "6", "grain": "7"}},
            {"id": 10, "kind": "bump", "at": [-250, 264], "set": {"strength": 0.02}, "in": {"height": "7"}},
        ],
        "output": {"at": [0, 0], "set": {"roughness": 0.85}, "in": {"color": "9", "normal": "10", "glow": "8"}},
    }
    lining = {
        "format": "material", "version": 1, "parameters": [heat],
        "nodes": [
            {"id": 1, "kind": "parameter", "at": [-750, 132], "set": {"name": "heat"}},
            {"id": 2, "kind": "own", "at": [-750, 0]},
            {"id": 3, "kind": "position", "at": [-1000, 264], "set": {"in": "model"}},
            {"id": 4, "kind": "noise", "at": [-750, 264], "set": {"scale": 1.7, "detail": 3, "style": "gradient"}, "in": {"position": "3"}},
            {"id": 5, "kind": "code", "name": "Hot Brick", "at": [-250, 132], "set": {
                "takes": "heat number, brick color, spots number", "gives": "color",
                "code": "let low = clamp(1.25 - (at.local.y - 0.5) / 2.2, 0.0, 1.0);\n"
                        "let t = clamp(heat * 1.2 * low + (spots - 0.5) * 0.5 - 0.2, 0.0, 1.0);\n"
                        "return vec4<f32>(vec3<f32>(1.0, 0.10 + 0.22 * t, 0.01 + 0.04 * t) * brick.rgb * (5.0 * t * t), 1.0);"},
             "in": {"heat": "1", "brick": "2.color", "spots": "4"}},
        ],
        "output": {"at": [0, 0], "in": {"color": "2.color", "metallic": "2.metallic", "roughness": "2.roughness", "normal": "2.normal", "glow": "5", "occlusion": "2.occlusion"}},
    }
    for name, made in (("coals", coals), ("lining", lining)):
        (folder / f"{name}.bsmat").write_text(json.dumps(made, indent=2) + "\n")


def looks(level, night, evening=False):
    level.world += ["size 200 60 200", "gravity 0 -9.81 0", "wind 0.8 0 0.3", "bounce 1", "mirrors 1"]
    if night:
        level.world += ["sky-ambient 0.3", "sky-air 2 clouds 0.35 stars 1 land 0.12 0.1 0.09",
                        "sun -0.45 -0.75 0.50 color 0.62 0.74 1 intensity 0.4 shadows", "mist 0.008 height 15",
                        "look natural adapt 0.25 even 0.1 0.15"]
    elif evening:
        level.world += ["sky-ambient 0.3", "sky-air 3 ice 0.25 land 0.12 0.1 0.09", "sun -0.50 -0.12 0.86 color 1 1 1 intensity 3 shadows",
                        "mist 0.006 height 15", "look natural adapt 0.4 even 0.1 0.15"]
    else:
        level.world += ["sky-top 0.05 0.09 0.22", "sky-horizon 0.9 0.45 0.2", "sky-ambient 0.62", "sky-texture @textures/sky_dusk.jpg",
                        "sun -0.62 -0.36 0.70 color 1 0.70 0.45 intensity 4.2 shadows", "fog 0.42 0.24 0.16 density 0.0035 start 30", "mist 0.006 height 15",
                        "look natural adapt 0.4 even 0.1 0.15"]


def solid(x, y, z, side=0.0, up=None):
    return f"collider box {nums(x, y, z)} static friction 0.6 offset {nums(side, y / 2 if up is None else up, 0)}"


def scenery(level):
    """What stands around, for all levels."""
    e = level.entity
    level.prefab("column", ("Column", [f"model @models/column.glb {CONCRETE}", solid(0.8, 3.6, 0.8)]))
    level.prefab("solid_wall", ("Wall", [f"model @models/solid_wall.glb {BRICK} {CONCRETE}", solid(4, 2.6, 0.5)]))
    level.prefab("lamp_post", ("Lamp post", ["model @models/lamp_post.glb", solid(0.4, 4, 0.4)]),
                 ("Light", 1, ["position 0 3.3 -0.95", f"light point 16 {WARM} intensity 36"]))
    level.prefab("column_light", ("Light", [f"light point 14 {WARM} intensity 30"]))
    for kind in "abc":
        level.prefab(f"yard_wall_{kind}", ("Yard wall", [f"model @models/yard_wall_{kind}.glb {BRICK.replace('sooted brick', 'brick') if kind == 'b' else BRICK} {CONCRETE}", solid(8, 5.5, 1.1)]))
    level.prefab("yard_gate", ("Yard gate", [f"model @models/yard_gate.glb {CONCRETE}", solid(1.7, 5.8, 1.5, -3.2)]),
                 ("Right side", 1, [solid(1.7, 5.8, 1.5, 3.2)]),
                 ("Back", 1, ["position 0 0 -3.1", solid(5, 5, 0.4)]))

    e("Ground", (0, 0, 0), 0, 'model @models/ground.glb material @materials/setts.bsmat on "setts" material @materials/cinders.bsmat on "slag"', "collider box 66 1 60 static friction 0.8 offset 0 -0.5 0")
    e("Furnace", (0, 0, 0), 0, 'model @models/furnace.glb animation "work" material @materials/coals.bsmat on "coals" material @materials/lining.bsmat on "lining"', "collider mesh @models/furnace_solid.glb static friction 0.6", "script @scripts/furnace.luau", "tags furnace")
    e("Hall sound", (0, 2, 0), 0, "reverb box 28 9 24 decay 1.5 damping 0.45 wet 0.32 fade 4")

    # The high wall. Gates: north and south in the middle, west at the rails, east in the north.
    k = 0
    for x in range(-24, 25, 8):
        for z, turn in ((-YARD_Z, 0), (YARD_Z, 180)):
            if x:
                e("Yard wall", (x, 0, z), turn, copy=f"yard_wall_{'bacabca'[(k * 3 + (z > 0)) % 7]}")
                k += 1
    for z in (-20, -12, -4, 4, 12, 20):
        for x, turn in ((-YARD_X, 90), (YARD_X, -90)):
            if (x < 0 and z == 20) or (x > 0 and z == -12):
                continue
            e("Yard wall", (x, 0, z), turn, copy=f"yard_wall_{'acbabcb'[(k * 3 + (x > 0)) % 7]}")
            k += 1
    for x, z, turn in ((0, -YARD_Z, 0), (0, YARD_Z, 180), (-YARD_X, 20, 90), (YARD_X, -12, -90)):
        e("Yard gate", (x, 0, z), turn, copy="yard_gate")

    # The inner wall: columns every four metres with walls between them.
    for x in range(-HALF_X, HALF_X + 1, 4):
        for z in (-HALF_Z, HALF_Z):
            e("Column", (x, 0, z), 0, copy="column")
    for z in range(-8, 9, 4):
        for x in (-HALF_X, HALF_X):
            e("Column", (x, 0, z), 0, copy="column")
    e("North gateway", (0, 0, -HALF_Z), 0, "model @models/gateway.glb")
    e("South gateway", (0, 0, HALF_Z), 0, "model @models/gateway.glb")
    for x in (-12, -8, -4, 4, 8, 12):
        for z in (-HALF_Z, HALF_Z):
            if (x, z) not in SOFT:
                e("Wall", (x, 0, z), 0, copy="solid_wall")
    for z in (-10, -6, -2, 2, 6, 10):
        for x in (-HALF_X, HALF_X):
            if (x, z) not in SOFT:
                e("Wall", (x, 0, z), 90, copy="solid_wall")
    for x, z in ((-10, -11.2), (10, -11.2), (-10, 11.2), (10, 11.2)):
        e("Column light", (x, 3.3, z), 0, copy="column_light")

    e("Crane", (0, 0, -7.4), 0, 'model @models/crane.glb animation "work"', "collider box 0.7 6 3.2 static offset -11.4 3 0")
    e("Crane foot", (11.4, 0, -7.4), 0, solid(0.7, 6, 3.2))
    e("Coal heap", (-20, 0, -1), 90, "model @models/coal_heap.glb", "collider box 4 1.5 2.4 static offset 0 0.75 -0.2", "tags coal")
    e("Cart", (15, 0, 20), 0, "model @models/cart.glb", solid(7, 1.7, 1.4))
    for x, z, turn in ((20.5, 20.2, 8), (21, 17.3, 85), (-22.5, -19.5, 20), (-9.5, 2.2, 90), (9.6, -2.4, 95), (22.5, -19, 0)):
        e("Ingots", (x, 0, z), turn, "model @models/ingots.glb", solid(1.9, 0.6, 1.4))
    for x, z, turn in ((-8, -17.5, 180), (8, -17.5, 180), (-8, 16.2, 0), (8, 16.2, 0), (-21, 5, 90), (21, 4, -90), (-21, -9, 90)):
        e("Lamp post", (x, 0, z), turn, copy="lamp_post")

    # Beyond the wall.
    for x, z, turn in ((-17, -38, 0), (14, -41, 0), (45, -8, 90), (-45, 8, 90), (20, 39, 0)):
        e("Hall", (x, 0, z), turn, f"model @models/hall.glb {BRICK} {CONCRETE}")
    for x, z in ((-29, -46), (2, -52), (33, -40), (52, 14), (-52, -14)):
        e("Chimney", (x, 0, z), 0, f"model @models/stack.glb {BRICK}")
        e("Chimney smoke", (x, 21.8, z), 0, "effect @effects/chimney.bsfx")
    for x, z in ((36, -24), (-38, -28), (-16, 40)):
        e("Tank", (x, 0, z), 0, "model @models/tank.glb")
    e("Tower", (-4, 0, -34), 0, 'model @models/tower.glb animation "work"')
    e("Tower", (38, 0, 22), 0, 'model @models/tower.glb animation "work"')
    left_behind(level)


# What people leave where they work: the prop, its place, how it is turned, and the box around it where it is in the way.
PROPS = [
    # A bench in the corner of the hall.
    ("workbench", (-12, 0, 11.42), 180, (1.33, 0.83, 0.58)), ("bench_vice", (-12.45, 0.83, 11.36), 180, None), ("hammer", (-11.95, 0.845, 11.25), (90, 70, 0), None),
    ("oil_can", (-11.55, 0.83, 11.5), 150, None), ("wooden_stool", (-11.1, 0, 10.75), 20, None), ("metal_toolbox", (-12.9, 0, 10.75), 100, None),
    ("wooden_broom", (-10.75, 0, 11.38), (12, 0, 0), None),
    # A stove to warm the hands.
    ("barrel_stove", (12.9, 0, 10.9), 215, (0.59, 0.86, 0.59)), ("wooden_stool", (12.1, 0, 11.2), 70, None), ("can_rusted", (12.35, 0, 10.6), 0, None),
    ("wooden_bucket", (13.2, 0, 10.1), 30, None),
    ("wooden_ladder", (12.6, 0, -10.9), 30, (0.8, 1.33, 0.6)), ("sledgehammer", (13.3, 0, -10.9), (17, 90, 0), None), ("pipe_wrench", (12.9, 0.03, -10.0), (90, 40, 0), None),
    # In the yard, along the high wall.
    ("wooden_crate", (-26.1, 0, -20.2), 86, (0.41, 0.35, 0.83)), ("wooden_crate", (-26.0, 0.35, -20.3), 97, None), ("wooden_crate", (-26.1, 0, -19.1), 80, (0.41, 0.35, 0.83)),
    ("wooden_bucket", (-25.4, 0, -21.3), 10, None), ("wooden_broom", (-26.95, 0, -18.1), (-13, 90, 0), None), ("can_rusted", (-25.6, 0, -19.6), 0, None),
    ("workbench", (26.4, 0, 9.4), 270, (1.33, 0.83, 0.58)), ("metal_toolbox", (26.4, 0.83, 9.1), 265, None), ("pipe_wrench", (26.3, 0.845, 9.75), (90, 200, 0), None),
    ("wooden_stool", (25.7, 0, 9.9), 0, None), ("oil_can", (26.5, 0, 8.4), 40, None),
    ("wooden_ladder", (-10.2, 0, -22.4), 8, (0.96, 1.33, 0.5)), ("sledgehammer", (-11.4, 0, -23.1), (-15, 0, 0), None),
    ("wooden_bucket", (-17.7, 0, 0.9), 110, None), ("wooden_crate", (12.6, 0, 22.5), 4, (0.83, 0.35, 0.41)), ("can_rusted", (13.3, 0, 22.3), 0, None),
]


def left_behind(level):
    e = level.entity
    for prop, at, turn, box in PROPS:
        e(prop.replace("_", " ").capitalize(), at, turn, f"model @props/{prop}.glb", *([solid(*box)] if box else []))
    # Broken bits at the foot of the walls, where nobody sweeps.
    dice = random.Random(5)
    walls = [(x, side * (HALF_Z - 0.3), 180 if side > 0 else 0) for x in (-12, -4, 4, 12) for side in (-1, 1)]
    walls += [(x, side * (HALF_Z + 0.3), 0 if side > 0 else 180) for x in (-12, -4, 4, 12) for side in (-1, 1)]
    walls += [(side * (YARD_X - 1.0), z, 90 if side < 0 else -90) for z in (-20, -4, 4, 12) for side in (-1, 1)]
    walls += [(x, side * (YARD_Z - 1.0), 180 if side > 0 else 0) for x in (-24, -16, -8, 8, 16, 24) for side in (-1, 1)]
    for x, z, turn in walls:
        e("Rubble", (x + dice.uniform(-0.8, 0.8) * (turn % 180 == 0), 0, z + dice.uniform(-0.8, 0.8) * (turn % 180 != 0)), turn, "model @models/rubble.glb")


# Walls of brick that break: the middle of each and the way that it stands.
SOFT = {(-8, -12): 0, (8, -12): 0, (-8, 12): 0, (8, 12): 0, (-14, -2): 90, (-14, 6): 90, (14, 2): 90, (14, -6): 90}


def walls(level):
    level.prefab("brick_wall", ("Brick wall", [
        'model @models/soft_wall.glb material @materials/sooted_bricks.bsmat on "brick"', "collider box 3.4 2.3 0.4 static friction 0.6 offset 0 1.15 0",
        "breakable bricks 0.4 0.19 0.2 strength 900 density 1700 held bottom seed 3 inside @textures/brick_color.jpg color 0.8 0.7 0.65 dust @effects/chips.bsfx sound hit_stone", "tags wall"]))
    level.prefab("barricade", ("Barricade", [
        "model @models/barricade.glb", "collider box 3.2 1.56 0.22 static friction 0.6 offset 0 0.78 0",
        "breakable planks 0.26 0.9 strength 1500 density 700 held bottom seed 5 inside @textures/wood_color.jpg dust @effects/splinters.bsfx sound hit_stone", "tags wall"]))


def people(level):
    for seat in range(1, 5):
        level.prefab(f"worker_{seat}", ("Worker", [
            f"model @models/worker_{seat}.glb graph @models/worker.bsanim", "collider capsule 0.34 1.8 character 75 friction 0 bounce 0 offset 0 0.9 0",
            "script @scripts/worker.luau", "tags worker"]))
    in_hands(level)


# Where hands hold what people carry, next to the joint it hangs on.
# `make_workers.py grips` says it for the gun. The joint is the wrist.
HANDS = {"hand.r": "degrees 133 71 -135", "hand.l": "degrees 47 71 -45"}
GRIPS = {"rivet_gun": [f'grip "hand.r" at 0.05 -0.085 0.1 {HANDS["hand.r"]}', f'grip "hand.l" at -0.045 -0.07 -0.11 {HANDS["hand.l"]}'],
         "hod": [f'grip "hand.r" at 0.24 0 0.1 {HANDS["hand.r"]}', f'grip "hand.l" at -0.24 0 0.1 {HANDS["hand.l"]}']}


def in_hands(level):
    """What people carry. It falls to the ground when somebody lets go of it."""
    level.prefab("rivet_gun", ("Rivet gun", ["model @models/rivet_gun.glb", "collider box 0.1 0.22 0.6 dynamic 5 friction 0.7 offset 0 -0.02 -0.2", *GRIPS["rivet_gun"], "script @scripts/rivet_gun.luau"]))
    level.prefab("hod", ("Hod", ["model @models/hod.glb", "collider box 0.4 0.24 0.34 dynamic 12 friction 0.8", *GRIPS["hod"]]))


def machines(level):
    for kind, wide, high, speed, size, priority, mass in (
            ("scrapper", 0.42, 1.3, 3.7, "small", 40, 90), ("breaker", 0.95, 2.2, 1.9, "big", 160, 500),
            ("spitter", 0.52, 2.0, 2.3, "small", 90, 160), ("colossus", 1.0, 4.2, 1.5, "giant", 250, 2000)):
        nodes = [(kind.capitalize(), [
            f'model @models/{kind}.glb animation "walk"', f"collider capsule {wide} {high} kinematic friction 0.2 bounce 0 offset 0 {high / 2} 0",
            f"walker speed {speed} acceleration {10 if size == 'small' else 5} priority {priority} size {size}", f"ragdoll mass {mass}", "script @scripts/machine.luau", f'param kind text "{kind}"', "tags machine"])]
        if kind in ("breaker", "colossus"):
            y, z = (1.5, 1.2) if kind == "breaker" else (4.0, 0.3)
            nodes.append(("Smoke", 1, [f"position 0 {y} {z}", f"effect @effects/exhaust.bsfx size {1 if kind == 'breaker' else 1.8}"]))
        level.prefab(kind, *nodes)
    level.prefab("steam_gun", ("Steam gun", ["model @models/turret_base.glb", solid(1.2, 1.8, 1.2)]),
                 ("Gun", 1, ["position 0 1.16 0", 'model @models/turret_gun.glb animation "idle"', "script @scripts/gun.luau"]))
    level.prefab("slag", ("Slag", ["model @models/slag_ball.glb", "light point 4 color 1 0.45 0.12 intensity 12", "script @scripts/slag.luau"]))
    level.prefab("scrap", ("Scrap", ["model @models/scrap.glb", "effect @effects/glint.bsfx", "script @scripts/scrap.luau"]))
    for kind in "abcd":
        level.prefab(f"wreck_{kind}", ("Wreck", [f"model @models/wreck_{kind}.glb", "script @scripts/wreck.luau"]))


def shift(name, title, night):
    level = Level(title)
    looks(level, night, evening=not night)
    level.world += ["navigation small radius 0.55 height 2.2 climb 0.45 slope 40 cell 0.275",
                    "navigation big radius 1 height 2.4 climb 0.45 slope 40 cell 0.5",
                    "navigation giant radius 1 height 4.3 climb 0.45 slope 40 cell 0.5"]
    scenery(level)
    walls(level)
    people(level)
    machines(level)
    everything(level)
    e = level.entity
    e("Rules", (0, 0, 0), 0, "script @scripts/rules.luau", f'param shift text "{name}"')
    e("Display", (0, 0, 0), 0, "script @scripts/display.luau")
    e("Camera", (0, 4, 14), 0, "camera fov 62 near 0.1 far 400 active", "script @scripts/camera.luau")
    e("Bell", (4.6, 0, 7.4), -30, 'model @models/bell.glb animation "idle"', solid(0.9, 2.3, 0.5), "script @scripts/bell.luau", "tags bell")
    for x, z in ((-1.2, 7.6), (1.2, 7.6), (-3.4, 7), (3.0, 8.2)):
        e("Start", (x, 0, z), 0, "tags start")
    for x, z, turn in ((0, -YARD_Z - 1.3, 180), (0, YARD_Z + 1.3, 0), (-YARD_X - 1.3, 20, -90), (YARD_X + 1.3, -12, 90)):
        e("Gate", (x, 0.05, z), turn, "tags gate")
    for (x, z), turn in SOFT.items():
        e("Brick place", (x, 0, z), turn, "script @scripts/place.luau", "tags place")
    for z in (-HALF_Z, HALF_Z):
        e("Gateway place", (0, 0, z), 0, "script @scripts/place.luau", 'param prefab text "barricade"', "param filled bool false", "tags place")
    for k, (x, z, turn) in enumerate(((5.5, -8.6, 0), (-5.5, 8.6, 180), (-10.6, -4.6, 90), (10.6, 4.6, -90))):
        e("Site", (x, 0, z), turn, f"model @models/turret_site.glb {CONCRETE}", solid(1.2, 0.35, 1.2), "script @scripts/site.luau",
          f"param ready bool {'true' if k == 0 and not night else 'false'}", "tags site")
    for x, z, turn in ((-17.5, -14.5, 10), (-18.8, -14.2, 35), (17.5, 12.6, 5), (17.2, 14, 50), (24.5, 8, 0), (-24.4, 10, 15), (-3.8, -19.6, 25), (4.6, 18.9, 70), (11.8, 9.8, 0), (-12, -9.9, 0)):
        e("Crate", (x, 0, z), turn, "model @models/crate.glb", "collider box 1 1 1 static friction 0.6 offset 0 0.5 0",
          "breakable planks 0.2 0.4 strength 120 density 500 held bottom seed 2 inside @textures/wood_color.jpg dust @effects/splinters.bsfx sound smash",
          "script @scripts/crate.luau", "tags crate")
    for x, z in ((-5, -18.6), (5.6, -20), (5.2, 17), (-6, 19.2), (-23.6, 15.4), (23.8, -7.4), (23.2, -16.4), (-17.2, 4.4)):
        e("Barrel", (x, 0, z), 0, "model @models/barrel.glb", solid(0.66, 1.05, 0.66), "script @scripts/barrel.luau", "tags barrel")
    fire_light(level)
    level.write(name)


def menu():
    level = Level("Foundry")
    looks(level, False)
    scenery(level)
    walls(level)
    everything(level, ui_only=True)
    e = level.entity
    e("Title", (8, 3, 11), 0, "camera fov 52 near 0.1 far 400 active", "script @scripts/title.luau")
    for (x, z), turn in SOFT.items():
        e("Brick wall", (x, 0, z), turn, 'model @models/soft_wall.glb material @materials/sooted_bricks.bsmat on "brick"')
    for seat, clip, x, z, turn in ((1, "idle", 5.6, 6.4, 40), (2, "work", 1.4, 5.0, 10), (3, "loaded", -2.6, 6.6, 60)):
        worker = e("Worker", (x, 0, z), turn, f'model @models/worker_{seat}.glb animation "{clip}"')
        for title, joint, model in (("Rivet gun", "gun", "rivet_gun"), ("Hod", "load", "hod")):
            if model == "rivet_gun" or clip == "loaded":
                e(title, (0, 0, 0), 0, f"parent {worker}", f'parent-joint "{joint}"', f"model @models/{model}.glb", *GRIPS[model])
    fire_light(level)
    level.write("menu")


def fire_light(level):
    """In front of both mouths of the furnace, and in it. Its script makes them as bright as the fire."""
    for z in (-2.7, 2.7):
        level.entity("Fire light", (0, 1.15, z), 0, "light point 14 color 1 0.42 0.12 intensity 36", "tags fire_light")
    level.entity("Hearth light", (0, 1.75, 0), 0, "light point 3.2 color 1 0.36 0.09 intensity 12", "tags hearth_light")


def everything(level, ui_only=False):
    """Files that only scripts name."""
    level.use("audio/foundry.bsbank")
    for picture in ["logo", "edges"] + [p.stem for p in sorted((HERE / "textures").glob("icon_*.png"))]:
        level.use(f"textures/{picture}.png")
    for effect in sorted((HERE / "effects").glob("*.bsfx")):
        if not ui_only or effect.stem in ("hearth_fire", "mouth_fire", "mouth_licks", "smoulder", "throat_fire", "alarm_smoke", "strong_sparks"):
            level.use(f"effects/{effect.name}")


if __name__ == "__main__":
    materials()
    menu()
    shift("day", "Evening shift", False)
    shift("night", "Night shift", True)
