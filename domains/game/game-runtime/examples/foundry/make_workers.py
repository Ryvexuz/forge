#!/usr/bin/env python3
"""Writes the four workers of this game to models/.

Their bodies and movements are from Microsoft Rocketbox (MIT, see ASSETS.md), from
https://github.com/microsoft/Microsoft-Rocketbox. What they wear on their backs and arms, their colours, and how they
hold things is made here. Each file named in PEOPLE and TAKES is needed as a GLB, by the program of
`platform/model-import`:

    convert .../Construction_Male_03/Export/Construction_Male_03.fbx FOLDER/people/Construction_Male_03.glb 1024
    convert .../all_animations_max_motextr_xy/m_run_fast_01.max.fbx FOLDER/moves/m_run_fast_01.glb

Then `make_workers.py FOLDER`, and make_levels.py afterwards. `make_workers.py grips` prints where the
hands go, for the levels.
"""

import math
import sys
from pathlib import Path

import numpy as np
from PIL import Image

from figures import Figure, Take, about, angles
from make_models import BRASS, COPPER, DARK, RUBBER
from shapes import Look, Model, frame, unit, vec

HERE = Path(__file__).parent

# Who, the hue of the blue cloth in degrees with its strength and brightness, and the light of the bands.
PEOPLE = {
    "worker_1": ("Construction_Male_03", (186, 0.75, 0.62), (0.10, 0.85, 1.0)),
    "worker_2": ("Construction_Male_07", (212, 0.45, 0.48), (1.0, 0.55, 0.08)),
    "worker_3": ("Construction_Male_04", (92, 0.52, 0.55), (0.35, 1.0, 0.25)),
    "worker_4": ("Construction_Female_01", (292, 0.42, 0.52), (0.85, 0.30, 1.0)),
}
TAKES = {"m": ("m_idle_neutral_01", "m_walk_neutral_02", "m_run_neutral", "m_run_fast_01"),
         "f": ("f_idle_neutral_01", "f_walk_neutral_01", "f_run_neutral_01", "f_run_fast_01")}
# Where what they carry hangs on a man of 1.85 metres.
GUN, LOAD = vec(0.095, 1.25, -0.16), vec(0, 1.13, -0.36)
# Where the wrists are next to the gun.
GRIPS = {"r": vec(0.05, -0.085, 0.10), "l": vec(-0.045, -0.07, -0.11)}
# Degrees by which hips turn when somebody runs to the side.
SIDE = 48


def carried(figure, at):
    """Such a place on somebody with other arms."""
    arm = sum(np.linalg.norm(figure.next_to(joint)[1]) for joint in ("forearm.l", "hand.l")) / 0.557
    return at * [arm, figure.high / 1.846, arm]


def noise(size, cells, dice):
    small = Image.fromarray((dice.random((cells, cells)) * 255).astype("u1"))
    return np.asarray(small.resize((size[0], size[1]), Image.BICUBIC), float) / 255


def dyed(image, cloth, seed):
    """Work clothes in another colour, and not fresh from the shop."""
    hue, strength, bright = cloth
    rgb = np.asarray(image.convert("RGB"), float) / 255
    high, low = rgb.max(2), rgb.min(2)
    span = np.maximum(high - low, 1e-6)
    r, g, b = np.moveaxis(rgb, 2, 0)
    was = np.where(high == b, 240 + 60 * (r - g) / span, np.where(high == g, 120 + 60 * (b - r) / span, 60 * (g - b) / span)) % 360
    full = span / np.maximum(high, 1e-6)
    blue = np.clip((full - 0.30) / 0.2, 0, 1) * np.clip(1 - (np.abs(was - 212) - 26) / 12, 0, 1)
    s, v = np.clip(full * strength, 0, 1), high * bright * 1.25
    k = (np.array([5, 3, 1])[:, None, None] + hue / 60) % 6
    new = np.moveaxis(v * (1 - s * np.clip(np.minimum(k, 4 - k), 0, 1)), 0, 2)
    rgb = rgb + blue[..., None] * (new - rgb)
    dice = np.random.default_rng(seed)
    size = image.size
    dirt = 0.5 * noise(size, 9, dice) + 0.3 * noise(size, 27, dice) + 0.2 * noise(size, 90, dice)
    dirt = np.clip((dirt - 0.42) / 0.28, 0, 1)[..., None] * 0.42
    skin = ((was < 45) & (full < 0.62) & (full > 0.18))[..., None]
    dirt = np.where(skin, dirt * 0.35, dirt)
    grey = rgb.mean(2, keepdims=True)
    rgb = rgb * 0.88 + grey * 0.12
    rgb = rgb * (1 - dirt) + np.array([0.055, 0.045, 0.038]) * dirt
    return Image.fromarray((np.clip(rgb, 0, 1) * 255 + 0.5).astype("u1"))


def pack(figure, glow):
    """Two tanks on the back with a gauge, and a band of light around each arm, so that friends see each other."""
    m = Model(skinned=True)
    for joint in ("chest", "upperarm.l", "upperarm.r"):
        m.node(joint, None, figure.place(joint))
    band = Look("band", tuple(0.35 * c for c in glow), 0.35, 0, glow=glow, strength=2.2)
    body = np.concatenate([part["points"] for part in figure.parts])
    high = figure.high / 1.846
    near = body[(np.abs(body[:, 0]) < 0.12) & (body[:, 1] > 1.12 * high) & (body[:, 1] < 1.40 * high)]
    back = near[:, 2].max()
    m.on("chest")
    y = 1.26 * high
    m.box((0, y, back + 0.022), (0.27, 0.34, 0.05), DARK, 0.018)
    for x in (-0.078, 0.078):
        m.lathe([(0, -0.22), (0.045, -0.21), (0.070, -0.17), (0.070, 0.13), (0.045, 0.18), (0.018, 0.19), (0.018, 0.23), (0, 0.23)],
                COPPER, 20, (x, y, back + 0.105), smooth=50)
        for up in (-0.12, 0.08):
            m.ring((x, y + up, back + 0.105), (0, 1, 0), 0.071, 0.009, BRASS, 20, 6)
    m.box((0, y, back + 0.168), (0.045, 0.22, 0.016), band, 0.005)
    m.cylinder((0, y + 0.20, back + 0.10), (0, y + 0.20, back + 0.135), 0.040, BRASS, 16)
    # The hose around the waist to the gun, and straps over the shoulders.
    gun = carried(figure, GUN)
    m.tube(bent([(0.078, y - 0.19, back + 0.12), (0.10, y - 0.26, back + 0.11), (0.19, y - 0.25, back + 0.02), (0.225, y - 0.20, -0.04),
                 (0.20, y - 0.13, -0.12), gun + vec(0.03, -0.02, 0.04)]), 0.013, RUBBER, 8)
    for x in (-0.10, 0.10):
        m.tube(bent(strap(body, x, y, back, high), 3), 0.011, DARK, 6)
    for end in "lr":
        m.on(f"upperarm.{end}")
        top, elbow = figure.place(f"upperarm.{end}"), figure.place(f"forearm.{end}")
        way = unit(elbow - top)
        middle = top + (elbow - top) * 0.62
        around(m, figure, middle, way, band)
    return m


def around(m, figure, middle, way, look, sides=28):
    """A band as wide as the sleeve is on each side."""
    u, v = frame(way)
    rims = []
    for along in (-0.022, 0.022):
        cut = section(figure, middle + way * along, way)
        cut = cut[np.linalg.norm(cut - middle - way * along, axis=1) < 0.13] - middle
        out = []
        for a in np.arange(sides) * math.tau / sides:
            side = math.cos(a) * u + math.sin(a) * v
            across = math.cos(a) * v - math.sin(a) * u
            near = np.abs(cut @ across) < 0.02
            out.append((cut[near] @ side).max() + 0.004)
        # Folds of the cloth do not show through.
        out = np.array(out)
        rims.append(np.maximum(out, 0.5 * (np.roll(out, 1) + np.roll(out, -1))))
    points, normals, uv, faces = [], [], [], []
    for k in range(sides + 1):
        a = k % sides * math.tau / sides
        side = math.cos(a) * u + math.sin(a) * v
        for row, along in enumerate((-0.022, 0.022)):
            points.append(middle + way * along + side * rims[row][k % sides])
            normals.append(side)
            uv.append((k / sides, row))
        if k < sides:
            n = 2 * k
            faces += [(n, n + 2, n + 1), (n + 1, n + 2, n + 3)]
    m.add(np.array(points), np.array(normals), np.array(uv), np.array(faces).reshape(-1), look)


def section(figure, at, way):
    """Where a plane cuts the figure, as points."""
    out = []
    for part in figure.parts:
        corners = part["points"][part["faces"]]
        high = (corners - at) @ way
        for i, k in ((0, 1), (1, 2), (2, 0)):
            cut = high[:, i] * high[:, k] < 0
            share = (high[cut, i] / (high[cut, i] - high[cut, k]))[:, None]
            out.append(corners[cut, i] + share * (corners[cut, k] - corners[cut, i]))
    return np.concatenate(out)


def bent(corners, count=6):
    """A smooth line through some places."""
    p = np.array(corners, float)
    p = [2 * p[0] - p[1], *p, 2 * p[-1] - p[-2]]
    out = []
    for a, b, c, d in zip(p, p[1:], p[2:], p[3:]):
        for t in np.arange(count) / count:
            out.append(0.5 * (2 * b + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t * t + (3 * b - a - 3 * c + d) * t ** 3))
    return [*out, p[-2]]


def strap(body, x, y, back, high):
    """A line over the shoulder, close to the cloth."""
    strip = body[(np.abs(body[:, 0] - x) < 0.035) & (body[:, 1] > y - 0.2) & (body[:, 1] < 1.52 * high)]
    line = []
    middle = vec(0, 1.24 * high, (strip[:, 2].max() + strip[:, 2].min()) / 2)
    for a in np.linspace(-0.16, 1.0, 14) * math.pi:
        # From the front below, over the top, to the pack.
        way = vec(0, math.sin(a), -math.cos(a))
        flat = (strip - middle) * [0, 1, 1]
        far = flat @ way
        side = np.linalg.norm(flat - far[:, None] * way, axis=1)
        close = far[(side < 0.03) & (far > 0)]
        if len(close):
            line.append(middle * [0, 1, 1] + vec(x, 0, 0) + way * (close.max() + 0.005))
    return line


def curl(figure):
    """Fingers around a handle."""
    for joint in figure.joints:
        if joint.startswith("finger"):
            turned, _ = figure.next_to(joint)
            number, part = int(joint[6]), int(joint[7])
            bend = (12, 22, 18)[part] if number == 0 else (48, 62, 40)[part]
            figure.stands[joint] = turned @ about((0, 0, 1), bend)


def sideways(run, way):
    """Hips and legs run to the side, the chest stays ahead. `way` is 1 to the left."""
    take = run.copy()
    hips = about((0, 1, 0), way * SIDE)
    # Half of the way back in each of two joints of the back, around the upright of the hips.
    upright = take.turns["hips"].transpose(0, 2, 1) @ vec(0, 1, 0)
    take.hips = take.hips @ hips.T
    before = {name: take.turns[name].copy() for name in ("spine1", "chest")}
    to_spine = take.turns["pelvis"] @ take.turns["spine"]
    axis = np.einsum("kji,kj->ki", to_spine, upright)
    take.turns["hips"] = hips @ take.turns["hips"]
    for name in ("spine1", "chest"):
        back = np.stack([about(a, -way * SIDE / 2) for a in axis])
        take.turns[name] = back @ before[name]
        axis = np.einsum("kji,kj->ki", take.turns[name], axis)
    return take


def wave(s):
    return math.sin(math.tau * s)


def hold(figure):
    """Where the gun and the hod are: movements of their own. Hands go where these go."""
    flat, none = np.eye(3), np.zeros(3)

    def x(degrees):
        return about((1, 0, 0), degrees)
    figure.hold("armed", 1, {"gun": lambda s: (none, flat), "load": lambda s: (none, flat)}, 2)
    # The gun held across the body, its end to the ground beside the left foot.
    figure.hold("low", 1, {"gun": lambda s: (vec(-0.035, -0.085, 0.02), about((0, 1, 0), 38) @ x(-30)), "load": lambda s: (none, flat)}, 2)
    figure.hold("shot", 0.14, {"gun": lambda s: (vec(0, 0.010 * (1 - s), 0.06 * (1 - s) ** 2), x(5 * (1 - s)))}, 8)
    figure.hold("loaded", 1.2, {"gun": lambda s: (vec(0.02, 0.06, 0.50), about((0, 0, 1), 38) @ x(68)),
                                "load": lambda s: (vec(0, 0.012 * wave(s), 0), flat)}, 13)
    figure.hold("work", 0.7, {"gun": lambda s: (vec(0, -0.07 + 0.07 * abs(math.sin(math.pi * s)), 0),
                                                x(-22 + 18 * math.sin(math.pi * s)))}, 17)


def worker(folder, name):
    who, cloth, glow = PEOPLE[name]
    figure = Figure(folder / "people" / f"{who}.glb")
    for look in figure.looks:
        if "body" in look["name"]:
            number = look["pbrMetallicRoughness"]["baseColorTexture"]["index"]
            figure.pictures[number] = dyed(figure.pictures[number], cloth, len(name) + ord(name[-1]))
        look["name"] = look["name"].split("_", 1)[-1]
    figure.joint("gun", "chest", carried(figure, GUN))
    figure.joint("load", "chest", carried(figure, LOAD))
    curl(figure)
    figure.wear(pack(figure, glow))
    idle, walk, jog, run = (Take(folder / "moves" / f"{take}.glb") for take in TAKES["f" if "Female" in who else "m"])
    idle = thinned(idle.part(0, 6).on_the_spot().closed(1.2), 3)
    at_the_gun(figure, idle)
    figure.clip("idle", idle)
    for take in (walk, jog, run):
        way = np.linalg.norm((take.hips[-1] - take.hips[0])[[0, 2]])
        take.speed = way / take.seconds * figure.place("hips")[1] / take.tall
        take.on_the_spot().closed(0.1)
    # The names in worker.bsanim, with the speed that each is for. Slower and faster ones are played like that.
    for clip, take, speed in (("walk", walk, 1.35), ("jog", jog, 3), ("run", run, 5.6), ("sprint", run, 7), ("back", jog, 3.0),
                              ("left", jog, 3.2), ("right", jog, 3.2)):
        seconds = take.seconds * take.speed / speed
        take = take.copy()
        if clip == "back":
            take.backwards()
        elif clip in ("left", "right"):
            take = sideways(take, 1 if clip == "left" else -1)
        take.lasting(seconds)
        in_step(figure, take)
        at_the_gun(figure, take)
        figure.clip(clip, take)
        print(f"  {clip}: {seconds:.2f} s, feet down at {', '.join(f'{t:.2f}' for t in sorted(sum(steps(figure, take), [])))}")
    hold(figure)
    return figure


def thinned(take, every):
    keep = np.arange(0, len(take.times), every)
    if keep[-1] != len(take.times) - 1:
        keep = np.append(keep, len(take.times) - 1)
    take.times, take.hips = take.times[keep], take.hips[keep]
    take.turns = {name: rows[keep] for name, rows in take.turns.items()}
    return take


def steps(figure, take):
    """When each foot comes down, the left ones first."""
    out = []
    for toe in ("toe.l", "toe.r"):
        high = np.array([figure.pose(take, k)[0][toe][1] for k in range(len(take.times) - 1)])
        down = high < high.min() + 0.035
        out.append([take.times[k] for k in range(len(down)) if down[k] and not down[k - 1]])
    return out


def in_step(figure, take):
    """The left foot comes down after a quarter, so that movements can go over into each other at any time."""
    first = steps(figure, take)[0][-1]
    count = len(take.times) - 1
    ahead = round((first / take.seconds - 0.25) * count)

    def rolled(rows):
        return np.concatenate([np.roll(rows[:-1], -ahead, 0), np.roll(rows[:-1], -ahead, 0)[:1]])
    take.hips = rolled(take.hips)
    take.turns = {name: rolled(rows) for name, rows in take.turns.items()}


def hands():
    """How hands are turned next to what they hold: fingers ahead, thumbs up, palms towards each other."""
    out = {}
    for end, side in (("r", 1), ("l", -1)):
        ahead = unit(vec(-0.25 * side, -0.25, -1))
        thumb = unit(vec(0, 1, 0) - ahead * ahead[1])
        z = thumb * side
        out[end] = np.stack([ahead, np.cross(z, ahead), z], 1)
    return out


def at_the_gun(figure, take):
    """Arms as they hold the gun. The game moves the hands to where they are wanted from there."""
    for end, turned in hands().items():
        side = 1 if end == "r" else -1
        figure.reach(take, end, "gun", GRIPS[end], turned, (0.75 * side, -0.65, 0.2))


def main():
    if sys.argv[1:] == ["grips"]:
        for end, turned in hands().items():
            print(f"hand.{end} at", *GRIPS[end], "degrees", *(round(a) for a in angles(turned)))
        return
    folder = Path(sys.argv[1])
    for name in sys.argv[2:] or PEOPLE:
        print(name)
        path = HERE / "models" / f"{name}.glb"
        count = worker(folder, name).save(path)
        print(f"  {count} triangles, {path.stat().st_size // 1024} KiB")


if __name__ == "__main__":
    main()
