#!/usr/bin/env python3
"""Writes the particle effects of this game to effects/."""

import json
from pathlib import Path

OUT = Path(__file__).parent / "effects"

FADE = [[0, 1, 1, 1, 1], [0.6, 1, 1, 1, 0.8], [1, 1, 1, 1, 0]]
RISE = [[0, 1, 1, 1, 0], [0.15, 1, 1, 1, 1], [0.5, 1, 1, 1, 0.7], [1, 1, 1, 1, 0]]
COOL = [[0, 1, 1, 1, 1], [0.5, 1, 0.55, 0.3, 1], [1, 0.45, 0.08, 0.02, 0]]


def puffs(lit=1, soft=0.4, blend="alpha"):
    return {"picture": "../textures/smoke.png", "grid": [4, 4], "frames": "any", "blend": blend, "lit": lit, "soft": soft}


def streaks(stretch=0.03):
    return {"blend": "add", "facing": {"kind": "velocity", "stretch": stretch}}


def once(name, count, **more):
    return {"name": name, "looping": False, "rate": 0, "bursts": [{"count": count}], **more}


def sparks(name, count, speed, life=(0.25, 0.8), angle=50, size=(0.012, 0.028), glow=22, color=None, **more):
    return once(name, list(count), life=list(life), shape={"kind": "cone", "angle": angle}, speed=list(speed), gravity=1,
                drag=0.5, hits={"bounce": 0.4, "friction": 0.2, "wear": 0.15, "radius": 0.5}, size=list(size),
                color=color or [[1, 0.6, 0.2, 1], [1, 0.4, 0.1, 1]], color_over=COOL, glow=glow, look=streaks(), **more)


def smoke(name, count, size, life, speed, tone=(0.10, 0.09, 0.085), dense=0.6, rise=-0.06, **more):
    out = once(name, list(count), life=list(life), speed=list(speed), shape={"kind": "sphere", "radius": 0.25}, gravity=rise,
               drag=1.8, turbulence={"speed": 0.6, "size": 1.4, "drift": 0.4}, size=list(size),
               size_over=[[0, 0.45], [0.4, 1], [1, 1.7]], angle=[0, 360], spin=[-25, 25],
               color=[[*tone, dense], [*(c * 1.7 for c in tone), dense]],
               color_over=[[0, 1, 1, 1, 0], [0.1, 1, 1, 1, 1], [0.5, 1, 1, 1, 0.6], [1, 1, 1, 1, 0]], look=puffs())
    out.update(more)
    return out


def flash(size, life=0.07, color=(1, 0.72, 0.4, 0.9), glow=9, lamp=None):
    out = once("flash", 1, life=life, speed=0, size=[size * 1.5, size * 2], angle=[0, 360], color=list(color), glow=glow,
               look={"picture": "../textures/flash.png", "blend": "add", "soft": min(1.2, max(0.15, size * 0.45))})
    if lamp:
        out["lamp"] = {"intensity": lamp[0], "range": lamp[1], "most": 1}
    return out


def fireball(count, size, speed, radius=0.4, glow=5):
    return once("fireball", list(count), life=[0.25, 0.6], shape={"kind": "sphere", "radius": radius}, speed=list(speed),
                gravity=-0.2, drag=4, size=list(size), size_over=[[0, 0.5], [0.25, 1], [1, 1.4]], angle=[0, 360],
                spin=[-60, 60], color=[[1, 0.42, 0.10, 1], [1, 0.62, 0.22, 1]],
                color_over=[[0, 1, 1, 1, 1], [0.4, 1, 0.6, 0.4, 0.9], [1, 0.3, 0.1, 0.05, 0]], glow=glow,
                look=puffs(0, 0.4, "add"))


def roar(name, rate, shape, size, life=(1.1, 1.8), speed=0, glow=2.8, lamp=None, **more):
    """The wide fire of make_fire.py, which moves by itself."""
    out = {"name": name, "rate": rate, "life": list(life), "shape": shape, "speed": speed, "size": list(size),
           "size_over": [[0, 0.7], [0.3, 1], [1, 1.05]], "color": [[1, 0.50, 0.15, 0.95], [1, 0.62, 0.23, 0.95]],
           "color_over": [[0, 1, 1, 1, 0], [0.22, 1, 1, 1, 1], [0.7, 1, 1, 1, 1], [1, 1, 1, 1, 0]], "glow": glow,
           "look": {"picture": "../textures/roar.png", "grid": [8, 8], "frames": 32, "blend": "premultiplied", "soft": 0.12,
                    "facing": {"kind": "upright", "foot": 0.12}}}
    if lamp:
        out["lamp"] = {"intensity": lamp[0], "range": lamp[1], "most": 1}
    out.update(more)
    return out


def embers(rate, radius, speed, life, size=(0.012, 0.030), angle=25):
    return {"name": "embers", "rate": rate, "life": list(life), "shape": {"kind": "cone", "angle": angle, "radius": radius},
            "speed": list(speed), "gravity": -0.02, "drag": 0.8, "turbulence": {"speed": 1.5, "size": 0.9, "drift": 1},
            "size": list(size), "color": [1, 0.42, 0.08, 1], "color_over": COOL, "glow": 14, "look": streaks(0.02)}


EFFECTS = {
    # The furnace
    "hearth_fire": [roar("flames", 7, {"kind": "cone", "angle": 0, "radius": 1.1}, (1.9, 2.6), lamp=(1.4, 7)),
                    embers(16, 1.0, (0.8, 2.0), (0.6, 1.2), angle=35)],
    "mouth_fire": [roar("flames", 5, {"kind": "box", "size": [0.7, 0.02, 0.6]}, (1.3, 1.9)),
                   embers(9, 0.4, (0.8, 2.0), (0.8, 1.9))],
    # What comes out under the arch when the fire is at its best.
    "mouth_licks": [roar("flames", 5, {"kind": "box", "size": [0.8, 0.05, 0.15]}, (1.5, 2.3), (0.8, 1.3), [0.2, 0.6])],
    # A fire that goes out.
    "smoulder": [{**smoke("smoke", (0, 0), (0.7, 1.1), (1.8, 3.0), (0.3, 0.7), (0.16, 0.155, 0.15), 0.5, -0.09), "looping": True,
                  "rate": 9, "bursts": [], "shape": {"kind": "box", "size": [1.2, 0.3, 0.3]}}],
    "throat_fire": [roar("flames", 5, {"kind": "cone", "angle": 0, "radius": 0.75}, (3.0, 4.2), lamp=(3.0, 14)),
                    embers(26, 0.8, (2, 4.5), (1.8, 4.0), (0.02, 0.05))],
    "chimney": [{"name": "smoke", "rate": 5, "life": [6, 9], "shape": {"kind": "cone", "angle": 7, "radius": 0.5},
                 "speed": [2.2, 3.2], "gravity": -0.02, "drag": 0.25, "wind": 1,
                 "turbulence": {"speed": 0.6, "size": 3, "drift": 0.5}, "size": [2.0, 3.0], "size_over": [[0, 0.5], [1, 3.2]],
                 "angle": [0, 360], "spin": [-9, 9], "color": [[0.06, 0.052, 0.055, 0.5], [0.12, 0.10, 0.10, 0.5]],
                 "color_over": [[0, 1, 1, 1, 0], [0.06, 1, 1, 1, 1], [0.5, 1, 1, 1, 0.55], [1, 1, 1, 1, 0]], "look": puffs(1, 0.5)}],
    "feed": [fireball((10, 14), (0.7, 1.3), (1, 3.5), 0.4), sparks("sparks", (40, 60), (2, 7), (0.5, 1.3), 40),
             flash(1.8, 0.16, lamp=(6, 12))],
    "coal_dust": [smoke("dust", (7, 10), (0.35, 0.6), (0.6, 1.2), (0.4, 1.2), (0.03, 0.03, 0.032), 0.6, 0.02)],
    "alarm_smoke": [{**smoke("smoke", (0, 0), (0.9, 1.5), (1.4, 2.4), (0.4, 1.0), (0.05, 0.045, 0.045), 0.7, -0.10),
                     "looping": True, "rate": 9, "bursts": [], "shape": {"kind": "sphere", "radius": 1.8}}],
    # Guns
    "muzzle": [flash(0.42, 0.05, (0.75, 0.9, 1, 0.9), 7, (1.6, 5)),
               sparks("sparks", (4, 7), (4, 9), (0.05, 0.16), 14, (0.010, 0.018), 18),
               smoke("steam", (1, 2), (0.16, 0.28), (0.25, 0.5), (0.6, 1.4), (0.5, 0.5, 0.52), 0.22)],
    "tracer": [once("rivet", 1, life=0.35, shape={"kind": "cone", "angle": 0}, speed=95, size=0.035,
                    color=[1, 0.72, 0.35, 1], color_over=[[0, 1, 1, 1, 1], [1, 1, 0.6, 0.4, 0.4]], glow=14,
                    hits={"bounce": 0, "wear": 1, "radius": 0.1}, look=streaks(0.016))],
    "sparks": [sparks("sparks", (12, 18), (2, 7)), flash(0.26, 0.06, lamp=(0.8, 3))],
    "weak_sparks": [sparks("sparks", (4, 6), (1.5, 5), (0.15, 0.4)), flash(0.14, 0.05)],
    "strong_sparks": [sparks("sparks", (26, 38), (3, 10), (0.3, 1.0), 60), flash(0.6, 0.09, lamp=(2, 5)),
                      fireball((2, 3), (0.25, 0.45), (0.5, 1.5), 0.05)],
    "chips": [smoke("dust", (3, 5), (0.18, 0.34), (0.4, 0.9), (0.4, 1.2), (0.26, 0.19, 0.16), 0.45, 0.02),
              sparks("bits", (4, 7), (1, 4), (0.4, 0.8), 45, (0.02, 0.04), 1, [[0.4, 0.2, 0.13, 1], [0.3, 0.26, 0.24, 1]])],
    "steam": [smoke("steam", (7, 10), (0.25, 0.45), (0.5, 1.1), (0.8, 2.2), (0.42, 0.43, 0.46), 0.4, -0.15)],
    "weld": [sparks("sparks", (9, 14), (1.5, 4.5), (0.25, 0.6), 60, (0.008, 0.018), 26, [0.75, 0.9, 1, 1]),
             flash(0.35, 0.06, (0.6, 0.85, 1, 0.9), 9, (1.4, 5))],
    "done": [once("ring", 26, life=[0.5, 0.8], shape={"kind": "ring", "radius": 0.7, "width": 0.1}, speed=[0.6, 1.2],
                  velocity=[0, [1.2, 2.6], 0], drag=1.5, size=[0.03, 0.06], color=[0.2, 0.9, 1, 1], color_over=FADE, glow=7,
                  look=streaks(0.04))],
    # Machines
    "boom": [fireball((8, 11), (0.9, 1.6), (1.5, 5)), smoke("smoke", (8, 11), (1.0, 1.7), (1.0, 2.2), (0.8, 2.6)),
             sparks("sparks", (35, 50), (4, 12), (0.4, 1.3), 80), flash(1.9, 0.09, lamp=(7, 13))],
    "big_boom": [fireball((16, 22), (2.0, 3.4), (3, 9), 1.0, 6), smoke("smoke", (18, 24), (2.2, 3.8), (2.0, 4.5), (1.5, 5)),
                 sparks("sparks", (90, 130), (6, 18), (0.6, 2.0), 85, (0.02, 0.05)), flash(4.4, 0.12, lamp=(14, 26))],
    "exhaust": [{**smoke("smoke", (0, 0), (0.30, 0.5), (0.7, 1.3), (0.8, 1.5), (0.05, 0.045, 0.045), 0.5, -0.05),
                 "looping": True, "rate": 7, "bursts": [], "shape": {"kind": "cone", "angle": 8, "radius": 0.05}}],
    "wind_up": [{**smoke("steam", (0, 0), (0.35, 0.6), (0.4, 0.8), (1.5, 3), (0.45, 0.42, 0.40), 0.4, -0.05), "looping": False,
                 "seconds": 0.8, "rate": 40, "bursts": [], "shape": {"kind": "cone", "angle": 35, "radius": 0.2}},
                {**sparks("sparks", (0, 0), (2, 6)), "seconds": 0.8, "rate": 60, "bursts": []}],
    "saw_sparks": [sparks("sparks", (14, 20), (2, 6), (0.2, 0.6), 35)],
    "slag_trail": [{**fireball((0, 0), (0.22, 0.42), (0, 0.3), 0.05, 4), "looping": True, "rate": 34, "bursts": []},
                   {**embers(24, 0.1, (0.2, 0.9), (0.3, 0.8)), "gravity": 0.5}],
    "slag_splash": [fireball((8, 11), (0.6, 1.1), (1.0, 4), 0.2), sparks("drops", (30, 42), (2.5, 8), (0.5, 1.2), 65, (0.03, 0.07), 9),
                    smoke("smoke", (4, 6), (0.7, 1.1), (0.8, 1.6), (0.5, 1.5)), flash(1.4, 0.10, lamp=(4, 8))],
    "stomp": [once("dust", [16, 22], life=[0.6, 1.3], shape={"kind": "ring", "radius": 0.6, "width": 0.3}, speed=[2.5, 5.5],
                   velocity=[0, [0.2, 0.8], 0], drag=3, size=[0.6, 1.1], size_over=[[0, 0.4], [1, 1.7]], angle=[0, 360],
                   spin=[-30, 30], color=[[0.16, 0.13, 0.12, 0.55], [0.24, 0.20, 0.18, 0.55]], look=puffs())],
    "arrive": [smoke("smoke", (10, 14), (1.2, 2.0), (1.2, 2.4), (0.6, 2.0), (0.09, 0.05, 0.045), 0.65)],
    # Walls and things
    "brick_dust": [smoke("dust", (9, 13), (0.6, 1.2), (0.8, 1.9), (0.8, 2.4), (0.30, 0.20, 0.165), 0.6, 0.02),
                   sparks("bits", (10, 16), (1.5, 6), (0.5, 1.1), 70, (0.03, 0.06), 1, [[0.45, 0.2, 0.13, 1], [0.35, 0.28, 0.25, 1]])],
    "splinters": [smoke("dust", (4, 6), (0.4, 0.7), (0.5, 1.0), (0.5, 1.5), (0.26, 0.19, 0.13), 0.4, 0.02),
                  sparks("bits", (12, 18), (1.5, 5), (0.5, 1.0), 70, (0.03, 0.055), 1, [[0.5, 0.33, 0.18, 1], [0.34, 0.22, 0.12, 1]])],
    "glint": [{"name": "glint", "rate": 5, "life": [0.5, 0.9], "shape": {"kind": "sphere", "radius": 0.25}, "speed": [0.1, 0.3],
               "gravity": -0.05, "size": [0.02, 0.05], "color": [0.35, 0.9, 1, 1], "color_over": RISE, "glow": 7,
               "look": {"blend": "add"}}],
    "pick": [once("bits", 14, life=[0.25, 0.5], shape={"kind": "sphere", "radius": 0.1}, speed=[1, 2.5], drag=2, size=[0.03, 0.05],
                  color=[0.35, 0.9, 1, 1], color_over=FADE, glow=8, look=streaks(0.03))],
    "steps": [smoke("dust", (2, 3), (0.12, 0.22), (0.3, 0.6), (0.2, 0.5), (0.22, 0.19, 0.17), 0.25, 0.0)],
    "vent": [{**smoke("steam", (0, 0), (0.5, 0.9), (1.2, 2.2), (0.9, 1.6), (0.30, 0.29, 0.31), 0.20, -0.06), "looping": True,
              "rate": 5, "bursts": [], "shape": {"kind": "cone", "angle": 12, "radius": 0.12}}],
}


def main():
    OUT.mkdir(exist_ok=True)
    for name, emitters in EFFECTS.items():
        for one in emitters:
            if one.get("bursts") == []:
                del one["bursts"]
        whole = {"format": "particle-effect", "version": 1, "emitters": emitters}
        if name in ("chimney", "throat_fire", "mouth_fire", "vent"):
            whole["warm_up"] = 8 if name == "chimney" else 2
        (OUT / f"{name}.bsfx").write_text(json.dumps(whole, indent=1) + "\n")
    print(f"{len(EFFECTS)} effects")


if __name__ == "__main__":
    main()
