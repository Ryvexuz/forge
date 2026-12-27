#!/usr/bin/env python3
"""Writes the watchman and the thief to models/, and the graph that moves them.

Their bodies and movements are from Microsoft Rocketbox (MIT, see ASSETS.md), from
https://github.com/microsoft/Microsoft-Rocketbox. The lamp in the hand of the watchman is made here. Each file named
in PEOPLE and TAKES is needed as a GLB, by the program of `platform/model-import`, as `make_workers.py` of the Foundry
says. Then `make_people.py FOLDER`, and make_yard.py afterwards.
"""

import json
import sys
from pathlib import Path

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent / "foundry"))

import numpy as np  # noqa: E402
from figures import Figure, Take, about  # noqa: E402
from make_workers import curl, in_step, steps, thinned  # noqa: E402
from shapes import Look, Model, unit, vec  # noqa: E402

DARK = Look("lamp_body", (0.03, 0.03, 0.035), 0.45, 0.6)
GLASS = Look("lamp_glass", (1.0, 0.92, 0.75), 0.2, glow=(1.0, 0.9, 0.7), strength=14)

# Who, which part of a long movement they stand still with, and their ways to go with the speed of each.
PEOPLE = {
    "guard": ("Security_Male_01", ("m_idle_neutral_01", 0, 6), (("walk", "m_walk_neutral_02", 1.3), ("jog", "m_run_neutral", 3),
                                                                   ("run", "m_run_fast_01", 5.5))),
    "burglar": ("Male_Adult_20", ("m_idle_nervous_01", 0, 8), (("sneak", "m_walk_fast_01", 1.8), ("jog", "m_run_neutral", 3.2),
                                                              ("run", "m_run_fast_02", 5.5))),
}
# Where the lamp is on a man of 1.85 metres, and the wrist next to it.
LAMP, WRIST = vec(0.27, 0.97, -0.16), vec(0.03, 0.075, 0.03)


def lamp(figure):
    """A torch as long as a hand and a half, shining ahead."""
    m = Model(skinned=True)
    m.node("lamp", None, figure.place("lamp"))
    m.on("lamp")
    at = figure.place("lamp")
    m.cylinder(at + vec(0, 0, 0.11), at + vec(0, 0, -0.10), 0.016, DARK, 16)
    m.cylinder(at + vec(0, 0, -0.10), at + vec(0, 0, -0.13), 0.016, DARK, 16, 0.027)
    m.cylinder(at + vec(0, 0, -0.13), at + vec(0, 0, -0.155), 0.027, DARK, 16)
    m.cylinder(at + vec(0, 0, -0.155), at + vec(0, 0, -0.157), 0.023, GLASS, 16)
    return m


def holding():
    """The right hand around the lamp: fingers down before they close, the thumb ahead."""
    ahead = unit(vec(-0.05, -0.96, -0.28))
    thumb = unit(vec(0, 0, -1) + ahead * ahead[2])
    return np.stack([ahead, np.cross(thumb, ahead), thumb], 1)


def low(take):
    """Bent forward as somebody who does not want to be seen, looking ahead all the same."""
    for joint, degrees in (("spine1", -11), ("chest", -9), ("neck", 9), ("head", 9)):
        # Around the axis from side to side, which is the last one of these joints.
        take.turns[joint] = take.turns[joint] @ about((0, 0, 1), degrees)
    return take


def person(folder, name):
    who, (still, start, end), ways = PEOPLE[name]
    figure = Figure(folder / "people" / f"{who}.glb")
    for look in figure.looks:
        look["name"] = look["name"].split("_", 1)[-1]
    if name == "guard":
        figure.joint("lamp", "chest", LAMP * (figure.high / 1.846))
        curl(figure)
        # The left hand holds nothing.
        for joint in [j for j in figure.stands if j.endswith(".l")]:
            del figure.stands[joint]
        figure.wear(lamp(figure))

    def clip(called, take):
        if name == "guard":
            figure.reach(take, "r", "lamp", WRIST, holding(), (0.6, -0.5, 0.6))
        figure.clip(called, take)
    clip("idle", thinned(Take(folder / "moves" / f"{still}.glb").part(start, end).on_the_spot().closed(1.2), 3))
    if name == "guard":
        clip("look", thinned(Take(folder / "moves" / "m_idle_look_around_01.glb").on_the_spot(), 2))
    paces = []
    for called, file, speed in ways:
        take = Take(folder / "moves" / f"{file}.glb")
        way = np.linalg.norm((take.hips[-1] - take.hips[0])[[0, 2]])
        own = way / take.seconds * figure.place("hips")[1] / take.tall
        take.on_the_spot().closed(0.1)
        take.lasting(take.seconds * own / speed)
        if called == "sneak":
            low(take)
        in_step(figure, take)
        clip(called, take)
        down = sorted(sum(steps(figure, take), []))
        paces.append((called, speed, down))
        print(f"  {called}: {take.seconds:.2f} s, feet down at {', '.join(f'{t:.2f}' for t in down)}")
    write_graph(name, paces, "look" if name == "guard" else None)
    return figure


def write_graph(name, paces, once):
    """Stands and goes at any speed, and looks around `once` when it is told to and stands."""
    moves = {"name": "moves", "blend_space": "moves"}
    graph = {
        "format": "animation-graph", "version": 1,
        "parameters": [{"name": "speed", "type": "float", "smoothing_hz": 5}],
        "clips": [{"name": "idle"}, *({"name": clip, "events": [{"name": "step", "time": round(float(t), 2)} for t in down]}
                                      for clip, _, down in paces)],
        "blend_spaces": [{"name": "moves", "axes": ["speed"], "samples": [
            {"clip": "idle", "at": [0]}, *({"clip": clip, "at": [speed]} for clip, speed, _ in paces)]}],
        "machines": [{"name": "body", "entry": "moves", "states": [moves], "transitions": []}],
        "layers": [{"name": "base", "machine": "body"}],
        "feet": [{"joint": f"foot.{end}", "reach": 0.3} for end in "lr"],
    }
    if once:
        graph["parameters"].append({"name": once, "type": "trigger"})
        graph["clips"].append({"name": once, "looping": False})
        machine = graph["machines"][0]
        machine["states"].append({"name": once, "clip": once})
        machine["transitions"] += [
            {"from": "moves", "to": once, "duration": 0.3, "when": [{"param": once, "op": "triggered"}, {"param": "speed", "op": "<", "value": 0.3}]},
            {"from": once, "to": "moves", "duration": 0.25, "when": [{"param": "speed", "op": ">", "value": 0.3}]},
            {"from": once, "to": "moves", "exit_time": 0.92, "duration": 0.35},
        ]
    (HERE / "models" / f"{name}_moves.bsanim").write_text(json.dumps(graph, indent=1) + "\n")


def main():
    folder = Path(sys.argv[1])
    for name in sys.argv[2:] or PEOPLE:
        print(name)
        path = HERE / "models" / f"{name}.glb"
        count = person(folder, name).save(path)
        print(f"  {count} triangles, {path.stat().st_size // 1024} KiB")


if __name__ == "__main__":
    main()
