"""Writes version 2 levels. The asset table fills itself: what a thing names is measured, and so is
everything that this names in turn, such as the pictures of a model or the modules of a script."""

import hashlib
import json
import re
import struct
from pathlib import Path

HERE = Path(__file__).parent
KINDS = {".glb": ("model", "models"), ".luau": ("script", "scripts"), ".bsfx": ("effect", "effects"),
         ".bsdecal": ("decal", "decals"), ".bsmind": ("mind", "minds"), ".bsmat": ("material", "materials"), ".wav": ("sound", "sounds"),
         ".ogg": ("sound", "sounds"), ".bsbank": ("sound-bank", "audio"), ".bsanim": ("animation", "models"),
         ".jpg": ("texture", "textures"), ".png": ("texture", "textures")}


def num(value):
    text = f"{value:.4f}".rstrip("0").rstrip(".")
    return "0" if text in ("-0", "") else text


def nums(*values):
    return " ".join(num(v) for v in values)


class Level:
    def __init__(self, title):
        self.title = title
        self.world, self.terrain, self.prefabs, self.entities = [], [], [], []
        self.assets = {}
        self.next = 1

    def use(self, file):
        """Puts a file of the project into the table, with all that it needs. Returns its name."""
        path = HERE / file
        kind, _ = KINDS[path.suffix]
        name = path.stem if kind not in ("texture", "script") else f"{path.stem}_{kind}"
        if name in self.assets:
            assert self.assets[name][1] == file, f"two files want the name {name}"
            return name
        data = path.read_bytes()
        self.assets[name] = (kind, file, hashlib.sha256(data).hexdigest(), len(data))
        if kind == "model":
            length = struct.unpack("<I", data[12:16])[0]
            for image in json.loads(data[20:20 + length]).get("images", []):
                if "uri" not in image:
                    continue
                self.use("textures/" + Path(image["uri"]).name)
        elif kind == "effect":
            for picture in re.findall(rb'"picture": "\.\./([^"]+)"', data):
                self.use(picture.decode())
        elif kind == "decal":
            made = json.loads(data)
            for slot in ("color", "normal", "surface", "glow"):
                if slot in made:
                    self.use((Path(file).parent / made[slot]).as_posix())
        elif kind == "material":
            made, here = json.loads(data), Path(file).parent
            if "of" in made:
                self.use((here / made["of"]).as_posix())
            else:
                named = [v for n in made["nodes"] for v in n.get("set", {}).values()] + list(made.get("touch", {}).values())
                for other in named:
                    if isinstance(other, str) and Path(other).suffix in KINDS:
                        self.use((here / other).as_posix())
        elif kind == "mind":
            def files(node):
                if node["do"] == "mind":
                    self.use((Path(file).parent / node["file"]).as_posix())
                for child in node.get("children", []):
                    files(child)
            files(json.loads(data)["root"])
        elif kind == "sound-bank":
            for sound in sorted(set(re.findall(rb'"\.\./(sounds/[^"]+)"', data))):
                self.use(sound.decode())
        elif kind == "script":
            for module in re.findall(rb'require\("([^"]+)"\)', data):
                here = Path(file).parent if module.startswith(b"./") else Path()
                self.use((here / module.decode()).as_posix() + ".luau")
        return name

    def body(self, lines):
        """Component lines. `@file` in one of them stands for the asset name of a file."""
        out = []
        for line in lines:
            out.append(re.sub(r"@([\w/.]+)", lambda m: self.use(m.group(1)), line))
        return out

    def prefab(self, name, *nodes):
        """Each node is (title, lines) or (title, parent number, lines), the root first."""
        text = [f"prefab {name}"]
        for number, node in enumerate(nodes, 1):
            title, parent, lines = node if len(node) == 3 else (node[0], None, node[1])
            text.append(f'  node {number} "{title}"')
            if parent:
                text.append(f"    parent {parent}")
            text += ["    " + line for line in self.body(lines)]
        self.prefabs.append("\n".join(text))

    def entity(self, title, at=(0, 0, 0), turn=0, *lines, copy=None):
        """`turn` is in degrees around the upright axis, or in degrees around x, then y, then z. Returns the number of the entity."""
        text = [f'entity {self.next} "{title}"', f"  position {nums(*at)}"]
        if turn:
            text.append(f"  rotation-degrees {nums(*(turn if isinstance(turn, tuple) else (0, turn, 0)))}")
        if copy:
            text.append(f"  copy-of {copy}")
        text += ["  " + line for line in self.body(lines)]
        self.entities.append("\n".join(text))
        self.next += 1
        return self.next - 1

    def write(self, name):
        parts = ["BSLEVEL 2", f'level "{self.title}"', "world\n" + "\n".join("  " + w for w in self.body(self.world))]
        if self.terrain:
            parts.append("terrain\n" + "\n".join("  " + t for t in self.body(self.terrain)))
        # The table is complete only once everything else has been said.
        table = []
        for asset, (kind, file, digest, size) in sorted(self.assets.items()):
            table.append(f'asset {asset} {kind} "{file}"\n  sha256 {digest}\n  bytes {size}')
        path = HERE / "levels" / f"{name}.bslevel"
        path.write_text("\n\n".join(parts + table + self.prefabs + self.entities) + "\n")
        print(f"{name}: {len(self.entities)} entities, {len(self.prefabs)} prefabs, {len(self.assets)} assets")
