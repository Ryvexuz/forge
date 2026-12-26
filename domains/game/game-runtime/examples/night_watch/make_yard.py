#!/usr/bin/env python3
"""Writes the models and the level of this example. Run it again after changing a script or the mind, because the
level holds sizes and hashes. It uses the tools of the Foundry beside it. Everything stands on y = 0, and -Z is ahead.
"""

import shutil
import sys
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))

import levelfile  # noqa: E402
from shapes import Look, Model  # noqa: E402

levelfile.HERE = HERE
FIGURES = HERE.parents[4] / "platform/game-script/examples/key_and_door/models"

PAVING = Look("paving", (0.24, 0.24, 0.25), 0.9)
JOINT = Look("joint", (0.09, 0.09, 0.09), 0.95)
BRICK = Look("brick", (0.34, 0.20, 0.15), 0.9)
STONE = Look("stone", (0.36, 0.35, 0.33), 0.85)
WOOD = Look("crate wood", (0.40, 0.27, 0.15), 0.8)
IRON = Look("iron", (0.16, 0.17, 0.19), 0.5, 1.0)
GOLD = Look("gold", (0.95, 0.68, 0.22), 0.25, 1.0)
LAMP = Look("lamp", (1.0, 0.85, 0.6), 0.3, glow=(1.0, 0.72, 0.36), strength=6)

YARD = 40  # metres along each side
SLAB = 4


def ground():
    m = Model()
    m.node("ground")
    m.box((0, -0.26, 0), (YARD, 0.5, YARD + 8), JOINT, 0, "Y")
    for i in range(YARD // SLAB):
        for k in range(YARD // SLAB + 2):
            at = (-YARD / 2 + SLAB * (i + 0.5), -0.05, -YARD / 2 - SLAB + SLAB * (k + 0.5))
            m.box(at, (SLAB - 0.03, 0.1, SLAB - 0.03), PAVING, 0.012, "xXYzZ")
    return m


def wall():
    m = Model()
    m.node("wall")
    m.box((0, 1.4, 0), (8, 2.8, 0.4), BRICK, 0.01)
    m.box((0, 2.86, 0), (8, 0.12, 0.56), STONE, 0.02)
    m.box((0, 0.15, 0), (8, 0.3, 0.5), STONE, 0.02)
    return m


def crate():
    m = Model()
    m.node("crate")
    m.box((0, 0.75, 0), (1.94, 1.44, 1.44), WOOD, 0.01)
    for x in (-0.95, 0.95):
        for y in (0.05, 1.45):
            m.box((x, y, 0), (0.1, 0.1, 1.5), IRON, 0.01)
        for z in (-0.7, 0.7):
            m.box((x, 0.75, z), (0.1, 1.5, 0.1), IRON, 0.01)
    return m


def post():
    m = Model()
    m.node("post")
    m.cylinder((0, 0, 0), (0, 0.25, 0), 0.16, IRON, 16)
    m.cylinder((0, 0.25, 0), (0, 2.7, 0), 0.05, IRON, 12)
    # Thin under the lamp, so that it does not stand in its own shadow.
    m.cylinder((0, 2.7, 0), (0, 2.9, 0), 0.02, IRON, 12)
    m.box((0, 3.05, 0), (0.26, 0.3, 0.26), LAMP, 0.02)
    m.box((0, 3.24, 0), (0.36, 0.06, 0.36), IRON, 0.01)
    return m


def chest():
    m = Model()
    m.node("chest")
    m.box((0, 0.25, 0), (0.8, 0.5, 0.5), WOOD, 0.02)
    m.box((0, 0.56, 0), (0.84, 0.12, 0.54), GOLD, 0.02)
    for x in (-0.3, 0.3):
        m.box((x, 0.27, 0), (0.07, 0.54, 0.54), GOLD, 0.01)
    m.box((0, 0.46, 0.27), (0.12, 0.14, 0.04), GOLD, 0.01)
    return m


def pebble():
    m = Model()
    m.node("pebble")
    m.box((0, 0, 0), (0.09, 0.07, 0.1), STONE, 0.02)
    return m


def level():
    level = levelfile.Level("Night watch")
    level.world += ["size 100 30 100", "gravity 0 -9.81 0", "sky-top 0.02 0.035 0.09", "sky-horizon 0.06 0.08 0.14",
                    "sky-ambient 0.5", "bounce 1", "mirrors 1",
                    "sun -0.4 -0.7 0.35 color 0.55 0.68 1 intensity 0.5 shadows",
                    "mist 0.015 height 6", "look natural adapt 0.4 even 0.1 0.15",
                    "navigation radius 0.45 height 1.8 climb 0.3 slope 45"]
    e = level.entity
    e("Ground", (0, 0, 0), 0, "model @models/ground.glb",
      f"collider box {YARD} 1 {YARD + 8} static friction 0.9 offset 0 -0.5 0")
    level.prefab("wall", ("Wall", ["model @models/wall.glb", "collider box 8 2.9 0.4 static offset 0 1.45 0"]))
    level.prefab("crate", ("Crate", ["model @models/crate.glb", "collider box 2 1.5 1.5 static offset 0 0.75 0"]))
    level.prefab("post", ("Lamp post", [
        "model @models/post.glb", "collider box 0.2 3 0.2 static offset 0 1.5 0"]),
        ("Lamp", 1, ["position 0 3.16 0", "light point 11 color 1 0.72 0.4 intensity 20 shadows"]))
    level.prefab("watchman", ("Watchman", [
        'model @models/guard.glb animation "idle"', "collider capsule 0.4 1.8 character 80 friction 0 bounce 0",
        "walker speed 2", "mind @minds/watchman.bsmind", "senses sight 13 angle 110 near 1.2 notice 0.7 remember 10 of thief",
        "script @scripts/watchman.luau", "tags watchman"]))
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
                       (-9, -13, 60), (10, -13, 130), (-2.5, 3, 90), (-14, 15, 45)):
        e("Crate", (x, 0, z), turn, copy="crate")
    for x, z in ((-9, 6), (9, 2), (0, -7), (5, 16)):
        e("Lamp post", (x, 0, z), copy="post")
    e("Chest", (0, 0, -3), 0, "model @models/chest.glb", "light point 3 color 1 0.75 0.3 intensity 2")
    for x, z, turn in ((0, -8, 180), (-12, 4, 90), (12, 6, -90)):
        e("Watchman", (x, 0.9, z), turn, copy="watchman")
    e("Thief", (0, 0.9, 19.5), 0, 'model @models/player.glb animation "idle"',
      "collider capsule 0.4 1.8 character 70 friction 0 bounce 0", "script @scripts/thief.luau", "tags thief")
    e("Camera", (0, 3, 24), 0, "camera fov 60 near 0.1 far 200 active", "script @scripts/camera.luau")
    level.write("yard")


def main():
    for figure in ("guard", "player"):
        shutil.copy(FIGURES / f"{figure}.glb", HERE / "models")
    for make in (ground, wall, crate, post, chest, pebble):
        print(f"{make.__name__}: {make().save(HERE / 'models' / f'{make.__name__}.glb')} triangles")
    level()


if __name__ == "__main__":
    main()
