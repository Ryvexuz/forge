"""For scripts that write levels: brings ready-made materials into a project, and makes boxes whose points say where
dirt lies and where edges are worn, as those materials want it."""

import json
import math
import shutil
from pathlib import Path

HERE = Path(__file__).parent


def bring(folder, *names):
    """Copies materials with their pictures, sounds and dust into a folder."""
    for name in names:
        made = json.loads((HERE / f"{name}.bsmat").read_text())
        files = [f"{name}.bsmat", *(v for v in made["touch"].values() if isinstance(v, str))]
        for node in made["nodes"]:
            files += [v for v in node.get("set", {}).values() if isinstance(v, str) and v.endswith(".jpg")]
        for file in files:
            to = Path(folder) / file
            to.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(HERE / file, to)


def bring_touch(folder, *names):
    """Copies sounds and dust by their names, for materials that are not from here."""
    for name in names:
        file = f"effects/{name}.bsfx" if name.startswith("dust") else f"sounds/{name}.wav"
        to = Path(folder) / file
        to.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(HERE / file, to)


def instance(folder, name, of, **values):
    """Writes a material that is another one with some parameters of its own."""
    made = {"format": "material", "version": 1, "of": f"{of}.bsmat", "values": values}
    (Path(folder) / f"{name}.bsmat").write_text(json.dumps(made, indent=2) + "\n")


def steps(half, bevel, rim, cell):
    """Places along one side of a box: the rounded edge, the end of what is worn, and so on."""
    out = [half, half - bevel]
    if half - bevel - rim > cell * 0.25:
        out.append(half - bevel - rim)
        inner = out[-1]
        count = max(1, math.ceil(2 * inner / cell))
        middle = [-inner + 2 * inner * k / count for k in range(1, count)]
    else:
        middle = []
    return sorted({-v for v in out} | set(out) | set(middle))


def worn_box(middle, size, bevel=0.02, cell=0.5, rim=0.05, faces="xXyYzZ"):
    """A box with round edges in small squares. Gives points, normals, how much each is an edge from 0 to 1, and
    rectangles of four points each."""
    half = [s / 2 for s in size]
    bevel = min(bevel, *(h * 0.9 for h in half))
    points, normals, edges, squares = [], [], [], []
    along = [steps(h, bevel, rim, cell) for h in half]
    for axis in range(3):
        u, v = (axis + 1) % 3, (axis + 2) % 3
        for sign in (-1, 1):
            if ("xyz"[axis] if sign < 0 else "XYZ"[axis]) not in faces:
                continue
            first = len(points)
            for b in along[v]:
                for a in along[u]:
                    at = [0.0] * 3
                    at[axis], at[u], at[v] = sign * half[axis], a, b
                    # The nearest place on a smaller box, and from there out by the radius of the edges.
                    core = [max(-(h - bevel), min(h - bevel, x)) for h, x in zip(half, at)]
                    out = [x - c for x, c in zip(at, core)]
                    long = math.sqrt(sum(x * x for x in out))
                    normal = [x / long for x in out]
                    points.append(tuple(m + c + n * bevel for m, c, n in zip(middle, core, normal)))
                    normals.append(tuple(normal))
                    near = min(half[u] - abs(a), half[v] - abs(b))
                    edges.append(max(0.0, 1.0 - near / (bevel + rim)) if rim else 0.0)
            wide = len(along[u])
            for row in range(len(along[v]) - 1):
                for column in range(wide - 1):
                    at = first + row * wide + column
                    squares.append((at, at + 1, at + 1 + wide, at + wide))
    return points, normals, edges, squares


def paint(dirt, worn=0.0):
    """The colour of a point: where the materials put dirt, and where they are worn, from 0 to 1."""
    return (1 - max(0.0, min(1.0, dirt)), 1 - max(0.0, min(1.0, worn)), 1.0)
