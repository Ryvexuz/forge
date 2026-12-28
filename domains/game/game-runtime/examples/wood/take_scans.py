#!/usr/bin/env python3
"""Makes `scans/` and `materials/pictures/` from the pictures that ASSETS.md lists: leaves cut out one by one, bark
and ground at the size that this example needs. Give it the folder with the unpacked downloads. Needs numpy and Pillow.
"""

import sys
from pathlib import Path

import numpy as np
from PIL import Image

HERE = Path(__file__).parent
TO = HERE / "scans"
# How many leaves there are down and across, and how long one is in the result.
LEAVES = dict(oak=("LeafSet016", (2, 3), 220), birch=("LeafSet014", (2, 3), 200), hazel=("LeafSet024", (3, 3), 200),
              fir=("LeafSet019", (3, 1), 620))
WHOLE = dict(oak_bark="Bark012", birch_bark="Bark007", pine_bark="Bark014")
GROUND = dict(turf="Ground037", litter="ScatteredLeaves009", path="Ground071")


def read(folder, name, kind, mode="RGB"):
    [path] = folder.glob(f"{name}_*_{kind}.jpg")
    return Image.open(path).convert(mode)


def shaded(folder, name):
    """The colours with a part of the shade in their gaps, which is finer than the renderer finds."""
    color = np.asarray(read(folder, name, "Color"), float)
    gaps = np.asarray(read(folder, name, "AmbientOcclusion", "L"), float)[..., None] / 255
    return Image.fromarray((color * gaps**0.7).round().astype(np.uint8))


def data(folder, name):
    """What the material of a ground knows besides colour and relief: how open, how rough and how high it is."""
    gaps, rough, high = (np.asarray(read(folder, name, k, "L"), float) / 255 for k in ("AmbientOcclusion", "Roughness", "Displacement"))
    # A single straw does not take the room of all others.
    low, top = np.percentile(high, (0.3, 99.7))
    # The scans are smoother than anything that lies in a wood for long.
    parts = gaps, rough**0.35, np.clip((high - low) / (top - low), 0, 1)
    return Image.fromarray((np.stack(parts, -1) * 255).round().astype(np.uint8))


def filled(color, there):
    """Gives everything around the leaves the colour of the nearest one, so that no edge gets a rim."""
    color, there = np.asarray(color, float) * there[..., None], there.astype(float)
    for _ in range(12):
        near = sum(np.roll(color, s, a) for s in (1, -1) for a in (0, 1))
        count = sum(np.roll(there, s, a) for s in (1, -1) for a in (0, 1))
        new = (there == 0) & (count > 0)
        color[new] = near[new] / count[new, None]
        there = np.maximum(there, new)
    return Image.fromarray(color.round().astype(np.uint8))


def alone(there):
    """Only what hangs together with the middle, for crumbs and parts of other leaves lie around it."""
    rows, columns = np.nonzero(there)
    nearest = np.argmin((rows - rows.mean()) ** 2 + (columns - columns.mean()) ** 2)
    grown = np.zeros_like(there)
    grown[rows[nearest], columns[nearest]] = True
    while True:
        wide = grown.copy()
        for axis in (0, 1):
            for step in (1, 2, 3):
                wide |= np.roll(wide, step, axis) | np.roll(wide, -step, axis)
        wide &= there
        if (wide == grown).all():
            return grown
        grown = wide


def leaves(folder, name, source, grid, length):
    color, bumps = read(folder, source, "Color"), read(folder, source, "NormalGL")
    clear = np.asarray(read(folder, source, "Opacity", "L"))
    down, wide = color.height // grid[0], color.width // grid[1]
    count = grid[0] * grid[1]
    # Side by side, each with its stalk at the bottom of its square, or at the right for a branch.
    all_colors = Image.new("RGBA", (count * length, length))
    all_bumps = Image.new("RGB", all_colors.size, (128, 128, 255))
    for i in range(count):
        y, x = i // grid[1] * down, i % grid[1] * wide
        part = alone(clear[y:y + down, x:x + wide] > 127)
        rows, columns = (np.flatnonzero(part.any(a)) for a in (1, 0))
        box = (x + columns[0], y + rows[0], x + columns[-1] + 1, y + rows[-1] + 1)
        inside = part[rows[0]:rows[-1] + 1, columns[0]:columns[-1] + 1]
        own = np.where(inside, clear[box[1]:box[3], box[0]:box[2]], 0)
        # The rim of a cut leaf shows what it lay on.
        core = inside.copy()
        for shift, axis in ((3, 0), (-3, 0), (3, 1), (-3, 1)):
            core &= np.roll(inside, shift, axis)
        if grid[1] == 1:
            core = inside
        scale = length / max(box[2] - box[0], box[3] - box[1])
        size = tuple(max(1, round((box[a + 2] - box[a]) * scale)) for a in (0, 1))
        alpha = Image.fromarray(own).resize(size, Image.LANCZOS)
        out = filled(color.crop(box), core).resize(size, Image.LANCZOS)
        out.putalpha(alpha)
        place = (i * length + (length - size[0]) // 2, length - size[1])
        all_colors.paste(out, place)
        all_bumps.paste(bumps.crop(box).resize(size, Image.LANCZOS), place)
    all_colors.save(TO / f"{name}.png", optimize=True)
    all_bumps.save(TO / f"{name}_normal.jpg", quality=90)


def main():
    folder = Path(sys.argv[1])
    TO.mkdir(exist_ok=True)
    for name, (source, grid, length) in LEAVES.items():
        leaves(folder, name, source, grid, length)
    for name, source in WHOLE.items():
        shaded(folder, source).save(TO / f"{name}.jpg", quality=86)
        read(folder, source, "NormalGL").save(TO / f"{name}_normal.jpg", quality=88)
    pictures = HERE / "materials" / "pictures"
    pictures.mkdir(parents=True, exist_ok=True)
    for name, source in GROUND.items():
        shaded(folder, source).save(pictures / f"{name}_ground_color.jpg", quality=86)
        read(folder, source, "NormalGL").save(pictures / f"{name}_ground_relief.jpg", quality=88)
        # Heights need all of their fine steps, and colour is what JPEG saves on.
        data(folder, source).save(pictures / f"{name}_ground_data.jpg", quality=88, subsampling=0)


if __name__ == "__main__":
    main()
