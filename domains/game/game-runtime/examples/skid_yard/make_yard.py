#!/usr/bin/env python3
"""Writes the models, the decals and the level of this example. Run it again after changing a script, because the
level holds sizes and hashes. It uses the tools of the Foundry beside it. Everything stands on y = 0, and -Z is ahead.
"""

import math
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))

import levelfile  # noqa: E402
from levelfile import nums  # noqa: E402
from shapes import Look, Model  # noqa: E402

levelfile.HERE = HERE
READY = HERE.parents[4] / "platform/decals/examples/decals"

PAVING = Look("paving", (0.30, 0.29, 0.27), 0.9)
JOINT = Look("joint", (0.12, 0.12, 0.115), 0.95)
PLASTER = Look("plaster", (0.56, 0.50, 0.41), 0.9)
STONE = Look("stone", (0.36, 0.35, 0.33), 0.85)
PAINT = Look("car paint", (0.42, 0.03, 0.025), 0.35, 0.0, coat=1.0)
TRIM = Look("trim", (0.03, 0.03, 0.033), 0.5)
GLASS = Look("glass", (0.02, 0.025, 0.03), 0.08)
RUBBER = Look("rubber", (0.025, 0.025, 0.027), 0.85)
RIM = Look("rim", (0.65, 0.66, 0.68), 0.3, 1.0)
LAMP = Look("lamp", (0.9, 0.88, 0.8), 0.2, glow=(1.0, 0.92, 0.75), strength=3)
BACK = Look("back lamp", (0.3, 0.01, 0.01), 0.3, glow=(1.0, 0.04, 0.02), strength=1.5)
WOOD = Look("crate wood", (0.46, 0.30, 0.16), 0.8)
IRON = Look("crate iron", (0.20, 0.21, 0.23), 0.5, 1.0)

YARD = 40  # metres along each side
SLAB = 4


def ground():
    m = Model()
    m.node("ground")
    m.box((0, -0.26, 0), (YARD, 0.5, YARD), JOINT, 0, "Y")
    count = YARD // SLAB
    for i in range(count):
        for k in range(count):
            at = (-YARD / 2 + SLAB * (i + 0.5), -0.05, -YARD / 2 + SLAB * (k + 0.5))
            m.box(at, (SLAB - 0.03, 0.1, SLAB - 0.03), PAVING, 0.012, "xXYzZ")
    return m


def wall():
    m = Model()
    m.node("wall")
    m.box((0, 1.25, 0), (8, 2.5, 0.4), PLASTER, 0.01)
    m.box((0, 2.56, 0), (8, 0.12, 0.56), STONE, 0.02)
    m.box((0, 0.15, 0), (8, 0.3, 0.5), STONE, 0.02)
    return m


def crate():
    m = Model()
    m.node("crate")
    m.box((0, 0, 0), (0.96, 0.96, 0.96), WOOD, 0.01)
    for x in (-0.46, 0.46):
        for y in (-0.46, 0.46):
            m.box((x, y, 0), (0.09, 0.09, 1.0), IRON, 0.01)
            m.box((x, 0, y), (0.09, 1.0, 0.09), IRON, 0.01)
            m.box((0, x, y), (1.0, 0.09, 0.09), IRON, 0.01)
    return m


def body():
    """Around the middle of the car's box, which is 0.75 m above the ground."""
    m = Model()
    m.node("body")
    # Outlines from the side, front to the left: Z ahead is negative.
    lower = [(-2.05, -0.30), (-2.05, 0.02), (-1.95, 0.12), (-0.85, 0.24), (1.55, 0.26), (2.0, 0.2), (2.05, -0.05), (2.0, -0.30)]
    cabin = [(-0.85, 0.22), (-0.15, 0.66), (0.85, 0.68), (1.5, 0.24)]
    along, up = (0, 0, 1), (0, 1, 0)
    m.prism([(z, y) for z, y in lower][::-1], (-0.88, 0, 0), along, up, 1.76, PAINT)
    m.prism([(z, y) for z, y in cabin][::-1], (-0.72, 0, 0), along, up, 1.44, GLASS)
    m.box((0, 0.675, 0.36), (1.4, 0.05, 1.0), PAINT, 0.02)
    m.box((0, -0.30, 0), (1.70, 0.12, 4.0), TRIM, 0.02)
    for side in (-1, 1):
        for z in (-1.35, 1.35):
            m.cylinder((side * 0.72, -0.4, z), (side * 0.895, -0.4, z), 0.42, TRIM, 28)
        m.box((side * 0.66, 0.0, -2.05), (0.3, 0.13, 0.04), LAMP, 0.01)
        m.box((side * 0.66, 0.06, 2.03), (0.34, 0.1, 0.05), BACK, 0.01)
    m.cylinder((0, 0.70, 0.2), (0, 0.80, 0.2), 0.12, TRIM, 16)
    m.cylinder((0, 0.80, 0.25), (0, 0.80, -0.75), 0.035, IRON, 12)
    return m


def wheel():
    m = Model()
    m.node("wheel")
    half = 0.11
    tyre = [(0.22, -half), (0.32, -half), (0.345, -half * 0.75), (0.35, 0), (0.345, half * 0.75), (0.32, half), (0.22, half)]
    m.lathe(tyre, RUBBER, 32, axis=(1, 0, 0), smooth=50)
    m.cylinder((-half * 0.75, 0, 0), (half * 0.75, 0, 0), 0.225, TRIM, 28)
    for spoke in range(5):
        angle = spoke * 2 * math.pi / 5
        reach = (0, math.cos(angle) * 0.21, math.sin(angle) * 0.21)
        for side in (-1, 1):
            m.cylinder((side * half * 0.8, 0, 0), (side * half * 0.8, *reach[1:]), 0.03, RIM, 8)
    m.cylinder((-half * 0.95, 0, 0), (half * 0.95, 0, 0), 0.06, RIM, 16)
    m.ring((0, 0, 0), (1, 0, 0), 0.222, 0.012, RIM, 32, 8)
    return m


def level():
    level = levelfile.Level("Skid yard")
    level.world += ["size 100 30 100", "gravity 0 -9.81 0", "sky-top 0.16 0.33 0.68", "sky-horizon 0.66 0.74 0.84",
                    "sky-ambient 0.42", "sun -0.55 -0.62 -0.35 color 1 0.95 0.86 intensity 3.4 shadows"]
    e = level.entity
    e("Ground", (0, 0, 0), 0, "model @models/ground.glb", f"collider box {YARD} 1 {YARD} static friction 0.9 offset 0 -0.5 0",
      "tags ground")
    level.prefab("wall", ("Wall", ["model @models/wall.glb", "collider box 8 2.6 0.4 static friction 0.6 offset 0 1.3 0"]))
    edge = YARD / 2 - 1
    for x in range(-16, 17, 8):
        e("Wall", (x, 0, -edge), copy="wall")
        e("Wall", (x, 0, edge), copy="wall")
        e("Wall", (-edge, 0, x), 90, copy="wall")
        e("Wall", (edge, 0, x), 90, copy="wall")
    e("Middle wall", (0, 0, -2), copy="wall")

    car = e("Car", (6, 0.8, 12), 0, "model @models/body.glb", "collider box 1.8 0.6 4 dynamic 1200",
            "vehicle force 9000 top 34 brake 14000 steer 34 grip 1.15 drag 0.4 gears 4", "script @scripts/car.luau", "tags car")
    for title, x, z, does in (("Front left", -0.85, -1.35, "steered braked"), ("Front right", 0.85, -1.35, "steered braked"),
                              ("Rear left", -0.85, 1.35, "driven braked"), ("Rear right", 0.85, 1.35, "driven braked")):
        level.entities.append("\n".join([f'entity {level.next} "{title}"', f"  parent {car}", f"  position {nums(x, -0.4, z)}",
                                         *["  " + line for line in level.body(["model @models/wheel.glb", f"wheel radius 0.35 {does}"])]]))
        level.next += 1
    e("Camera", (6, 3, 18), 0, "camera fov 60 near 0.1 far 300 active", "script @scripts/camera.luau")

    for row in range(3):
        for place in range(3 - row):
            e("Crate", (-10 + place * 1.02 + row * 0.51, 0.5 + row, -9), 0, "model @models/crate.glb",
              "collider box 1 1 1 dynamic 30 friction 0.6")

    # Marks that are there from the start. They point down, so on a wall they are turned by hand below.
    for x, z, turn in ((6, 4, 0), (6, -9, 90), (-6, -9, 180), (-6, 9, -90)):
        e("Arrow", (x, 0, z), turn, "decal @decals/arrow.bsdecal")
    for x, z, turn, size in ((1.5, 7, 20, 1.2), (-12, 3, 130, 1.8), (12, -13, 250, 1.4)):
        e("Puddle", (x, 0, z), turn, f"decal @decals/puddle.bsdecal size {size}")
    for number, (x, z, turn) in enumerate(((3, 1.5, 40), (-3, -12, 100), (13, 8, 200))):
        e("Cracks", (x, 0, z), turn, f"decal @decals/cracks.bsdecal size 2 picture {number}")
    # Turned by 90 degrees about X they hang on the wall in the middle.
    level.entities.append("\n".join([f'entity {level.next} "Cracks in the wall"', "  position -2.2 1.5 -1.8", "  rotation-degrees 90 0 0",
                                     *["  " + line for line in level.body(["decal @decals/cracks.bsdecal size 1.4 picture 3"])]]))
    level.next += 1
    # Only scripts name these.
    for name in ("bullet_hole", "scorch", "tyre_track"):
        level.use(f"decals/{name}.bsdecal")
    level.write("yard")


def main():
    for name in ("arrow", "bullet_hole", "cracks", "puddle", "scorch", "tyre_track"):
        for file in READY.glob(f"{name}*"):
            if file.stem == name or file.stem.startswith(name + "_"):
                shutil.copy(file, HERE / "decals" / file.name)
    for make in (ground, wall, crate, body, wheel):
        print(f"{make.__name__}: {make().save(HERE / 'models' / f'{make.__name__}.glb')} triangles")
    level()


if __name__ == "__main__":
    main()
