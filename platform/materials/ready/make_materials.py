#!/usr/bin/env python3
"""Writes the ready-made materials that wear the surfaces of make_pictures.py.

They are alike on purpose: whoever knows the parameters of one knows those of all. Usage:
make_materials.py
"""
import json
from pathlib import Path

HERE = Path(__file__).parent

# Of each: metres of its pictures, pieces in them, how they are laid, how much pieces and broad
# patches differ in brightness, tint, dirt with its colour, wear, metres of dirt above the floor,
# and what it is like to touch: grip of tyres, sounds and dust.
STONE, EARTH = ("step_stone", "hit_stone", "dust_stone"), ("step_gravel", "hit_earth", "dust_earth")
WOOD, METAL = ("step_wood", "hit_wood", "dust_earth"), ("step_metal", "hit_metal", None)
SOFT = ("step_soft", "hit_earth", "dust_earth")
ALL = {
    "stones": ([1.8, 1.8], [3, 6], "bricks", 0.24, 0.15, [1, 1, 1], 0.4, [0.075, 0.068, 0.045], 0.4, 0.9, STONE),
    "paving": ([2.0, 2.0], [4, 4], "tiles", 0.20, 0.14, [1, 1, 1], 0.4, [0.085, 0.070, 0.050], 0.3, 1.0, STONE),
    "concrete": ([2.0, 2.0], [1, 1], "loose", 0.0, 0.17, [1, 1, 1], 0.35, [0.085, 0.075, 0.058], 0.4, 1.0, STONE),
    "plaster": ([2.0, 2.0], [1, 1], "loose", 0.0, 0.11, [1, 1, 1], 0.35, [0.150, 0.115, 0.075], 0.4, 0.9, STONE),
    "bricks": ([1.0, 1.0], [4, 12], "bricks", 0.30, 0.14, [1, 1, 1], 0.35, [0.070, 0.055, 0.042], 0.4, 0.9, STONE),
    "planks": ([2.4, 1.2], [1, 8], "boards", 0.28, 0.11, [1, 1, 1], 0.35, [0.055, 0.042, 0.030], 0.4, 0.8, WOOD),
    "bark": ([1.0, 1.0], [1, 1], "loose", 0.0, 0.17, [1, 1, 1], 0.3, [0.060, 0.080, 0.030], 0.3, 0.8, WOOD),
    "soil": ([1.4, 1.4], [1, 1], "loose", 0.0, 0.21, [1, 1, 1], 0.2, [0.050, 0.035, 0.022], 0.0, 0.6, SOFT),
    "moss": ([1.0, 1.0], [1, 1], "loose", 0.0, 0.24, [1, 1, 1], 0.2, [0.060, 0.045, 0.025], 0.0, 0.5, SOFT),
    "metal": ([1.4, 1.4], [1, 1], "loose", 0.0, 0.10, [0.10, 0.23, 0.26], 0.35, [0.110, 0.055, 0.030], 0.4, 0.7, METAL),
    "roof": ([1.2, 1.2], [6, 8], "roof", 0.30, 0.15, [1, 1, 1], 0.4, [0.055, 0.060, 0.030], 0.3, 0.8, STONE),
    "gravel": ([1.0, 1.0], [1, 1], "loose", 0.0, 0.17, [1, 1, 1], 0.25, [0.070, 0.055, 0.038], 0.0, 0.7, EARTH),
}
# How far one thing can be from another in hue, brightness and roughness, where that is natural.
DIFFER = {"planks": (0.012, 0.10, 0.06), "bricks": (0.008, 0.08, 0.05), "concrete": (0.006, 0.07, 0.05),
          "metal": (0.015, 0.10, 0.08)}
# Metres that are worn along the edges of flat sides. What often goes on in the next thing, such as a wall
# of bricks, has none.
EDGE = {"planks": 0.03, "metal": 0.03, "concrete": 0.04}
# Metres between the lowest and the highest that the pictures of heights know, for those that show it from close by.
# Joints of bricks and slabs are about a centimetre deep in that, and stones stand out by two.
DEPTH = {"stones": 0.035, "paving": 0.016, "bricks": 0.016, "gravel": 0.018, "soil": 0.015, "moss": 0.02}
# Those that stand on something. The others lie.
STANDS = ("stones", "concrete", "plaster", "bricks", "planks", "bark", "metal")


class Graph:
    """Boxes in columns, each with the inputs that others give and those that are numbers."""

    def __init__(self):
        self.nodes, self.parameters, self.rows = [], [], {}

    def node(self, column, kind, name="", sets=None, **wires):
        row = self.rows.get(column, 0)
        self.rows[column] = row + 1
        node = {"id": len(self.nodes) + 1, "kind": kind, "at": [column * 260 - 2600, row * 190]}
        if name:
            node["name"] = name
        if sets:
            node["set"] = sets
        if wires:
            node["in"] = wires
        self.nodes.append(node)
        return str(node["id"])

    def parameter(self, name, value, about, most=None):
        kind = {"name": name, "type": "color" if isinstance(value, list) else "number", "value": value}
        if most is not None:
            kind["range"] = [0, most]
        self.parameters.append(kind | {"about": about})
        return self.node(0, "parameter", sets={"name": name})


def material(name, row=None, depth=None, folder=HERE):
    """Writes one. Examples with pictures of their own give the row of their material, its depth and their folder."""
    size, cells, lay, pieces, broad, tint, dirt, dirt_color, wear, grip, touch = row or ALL[name]
    depth = depth or DEPTH.get(name)
    g = Graph()
    paint = "The colour of the paint" if name == "metal" else "What its colour is multiplied with"
    tint = g.parameter("tint", tint + [1], paint)
    scale = g.parameter("scale", 1, "How much larger everything on it is", 4)
    relief = g.parameter("relief", 1, "How deep it looks", 2)
    moves = g.parameter("moves", 0, "1 for things that move, so that it goes along with them", 1)
    along = g.parameter("along", 0, "1 for pieces that turn with a road. Roads of a level have that by themselves", 1)
    dirt = g.parameter("dirt", dirt, "Dirt in hollows, in patches, and where the model is painted less red", 1)
    dirt_color = g.parameter("dirt_color", dirt_color + [1], "The colour of the dirt")
    sets = {"color": f"pictures/{name}_color.jpg", "relief": f"pictures/{name}_relief.jpg",
            "data": f"pictures/{name}_data.jpg", "size": size, "cells": cells, "lay": lay}
    wires = {"scale": scale, "strength": relief, "moves": moves, "along": along}
    if cells != [1, 1] and lay != "roof":
        wires["turn"] = g.parameter("turn", 0, "1 for a quarter turn, such as boards that stand", 1)
    if depth:
        wires["depth"] = g.parameter("depth", depth, "Metres from its highest places to its lowest. 0 is flat", 0.1)
    if name in DIFFER:
        hue, bright, dull = DIFFER[name]
        hue = g.parameter("each_hue", hue, "How far the hue of one thing is from another, 1 for all the way around", 0.5)
        bright = g.parameter("each_light", bright, "How much brighter or darker one thing is than another", 1)
        dull = g.parameter("each_rough", dull, "How much rougher or smoother one thing is than another", 1)
        place = g.parameter("each_place", 1, "1 for other pieces of the pictures on each thing, 0 for the same", 1)
        chance = g.node(0, "chance")
        wires["other"] = g.node(0, "multiply", "Its Pieces", a=f"{chance}.x", b=place)
        apart = g.node(1, "remap", "Below and Above", {"new_low": -1, "new_high": 1}, x=chance)
        apart = g.node(2, "split", "How It Differs", x=apart)
    laid = g.node(1, "surface", "The Surface", sets, **wires)
    painted = g.node(1, "vertex_color")
    painted = g.node(2, "split", "Painted on the Model", x=painted)

    # How bright: another one for each piece, and for each patch of the world.
    light = g.node(2, "remap", "Patches Differ", {"new_low": 1 - broad, "new_high": 1 + broad}, x=f"{laid}.broad")
    if pieces:
        each = g.node(2, "remap", "Pieces Differ", {"new_low": 1 - pieces, "new_high": 1 + pieces}, x=f"{laid}.piece")
        light = g.node(3, "multiply", a=light, b=each)
    if name == "metal":
        # Half and more of the height is paint. Only that has the colour.
        paint = g.node(2, "smoothstep", "Where Paint Is", {"low": 0.35, "high": 0.65}, x=f"{laid}.height")
        color = g.node(3, "mix", "Paint or Rust", {"a": [1, 1, 1]}, b=tint, share=paint)
        color = g.node(4, "multiply", a=f"{laid}.color", b=color)
    else:
        color = g.node(4, "multiply", a=f"{laid}.color", b=tint)
    if name in DIFFER:
        each = g.node(3, "multiply", a=f"{apart}.y", b=bright)
        each = g.node(4, "add", "Each Its Brightness", {"b": 1}, a=each)
        light = g.node(4, "multiply", a=light, b=each)
        turn = g.node(3, "multiply", a=f"{apart}.x", b=hue)
        color = g.node(4, "hue", "Each Its Hue", color=color, turn=turn)
    color = g.node(5, "multiply", "Clean", a=color, b=light)

    # Dirt lies deep, in patches, near the floor, and where the model says that things meet.
    deep = g.node(2, "invert", "Hollows", x=f"{laid}.height")
    met = g.node(3, "invert", "Where Things Meet", x=f"{painted}.x")
    ends = g.node(1, "edges")
    corner = g.node(2, "smoothstep", "In Its Corners", {"low": 0.15, "high": 0}, x=f"{ends}.corner")
    met = g.node(4, "greatest", a=met, b=corner)
    lies = g.node(3, "add", a=deep, b=f"{laid}.broad")
    lies = g.node(4, "multiply", sets={"b": 0.5}, a=lies)
    lies = g.node(5, "add", a=lies, b=met)
    if name in STANDS:
        foot = g.parameter("foot", 0, "Metres that dirt goes up from its lowest point. 0 for none", 3)
        high = g.node(3, "greatest", sets={"b": 0.001}, a=foot)
        splash = g.node(4, "divide", a=f"{ends}.foot", b=high)
        splash = g.node(5, "smoothstep", "Splashed", {"low": 1, "high": 0}, x=splash)
        on = g.node(4, "choose", "With a Foot", {"b": 0.001, "then": 0.7, "else": 0}, a=foot)
        splash = g.node(6, "multiply", a=splash, b=on)
        lies = g.node(7, "add", a=lies, b=splash)
    amount = g.node(8, "multiply", a=lies, b=dirt)
    dirty = g.node(9, "smoothstep", "Dirty", {"low": 0.16, "high": 0.56}, x=amount)
    # What is dirty keeps some of its pattern.
    shade = g.node(6, "remap", sets={"new_low": 0.6, "new_high": 1.3}, x=f"{laid}.height")
    mud = g.node(7, "multiply", "Dirt", a=dirt_color, b=shade)

    if wear:
        wear = g.parameter("wear", wear, "Lighter edges, where flat sides end and where the model is painted less green", 1)
        edge = g.parameter("edge", EDGE.get(name, 0), "Metres that are worn along the edges of flat sides", 0.5)
        out = g.node(3, "invert", "Painted Edges", x=f"{painted}.y")
        wide = g.node(1, "greatest", sets={"b": 0.0001}, a=edge)
        near = g.node(2, "smoothstep", "Edges", {"high": 0}, x=f"{ends}.edge", low=wide)
        out = g.node(4, "greatest", a=out, b=near)
        high = g.node(4, "multiply", sets={"b": 0.6}, a=f"{laid}.height")
        out = g.node(5, "add", a=out, b=high)
        out = g.node(6, "multiply", a=out, b=wear)
        out = g.node(7, "smoothstep", "Worn", {"low": 0.22, "high": 0.62}, x=out)
        out = g.node(8, "remap", sets={"new_low": 1, "new_high": 1.45}, x=out)
        color = g.node(9, "multiply", "Clean and Worn", a=color, b=out)
    color = g.node(10, "mix", "Color", a=color, b=mud, share=dirty)
    rough = f"{laid}.roughness"
    if name in DIFFER:
        each = g.node(3, "multiply", a=f"{apart}.z", b=dull)
        rough = g.node(9, "add", "Each Its Roughness", a=rough, b=each)
    rough = g.node(10, "mix", "Dirt Is Dull", {"b": 0.95}, a=rough, share=dirty)

    step, hit, dust = touch
    touch = {"grip": grip, "step": f"sounds/{step}.wav", "hit": f"sounds/{hit}.wav"}
    if dust:
        touch["dust"] = f"effects/{dust}.bsfx"
    file = {"format": "material", "version": 1, "touch": touch, "parameters": g.parameters, "nodes": g.nodes,
            "output": {"at": [260, 0], "in": {"color": color, "roughness": rough, "normal": f"{laid}.normal",
                                              "occlusion": f"{laid}.occlusion"}}}
    lines = ["{"]
    for at, (key, value) in enumerate(file.items()):
        comma = "," if at + 1 < len(file) else ""
        if isinstance(value, list):
            lines.append(f'  "{key}": [')
            lines += [f"    {json.dumps(item)}{',' if i + 1 < len(value) else ''}" for i, item in enumerate(value)]
            lines.append(f"  ]{comma}")
        else:
            lines.append(f'  "{key}": {json.dumps(value)}{comma}')
    (Path(folder) / f"{name}.bsmat").write_text("\n".join(lines + ["}", ""]))


if __name__ == "__main__":
    for name in ALL:
        material(name)
