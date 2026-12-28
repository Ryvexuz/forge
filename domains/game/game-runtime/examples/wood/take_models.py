#!/usr/bin/env python3
"""Makes the scanned stones, stumps, roots, branches, ferns and shrubs in `models/` from the downloads that
ASSETS.md lists. Give it the folder that has them, one folder with a .gltf for each, and
the names of models if not all are wanted. Needs numpy and Pillow.

Every model has its foot at the origin and +Y up. Numbers are kept as small as `KHR_mesh_quantization` allows.
"""

import io
import json
import struct
import sys
from pathlib import Path

import numpy as np
from PIL import Image

HERE = Path(__file__).parent
KINDS = {5121: np.uint8, 5123: np.uint16, 5125: np.uint32, 5126: np.float32}
WIDE = {"SCALAR": 1, "VEC2": 2, "VEC3": 3}

# Of which scan, and which of its meshes: how far along x and z each lies, how far it is turned in degrees, its size.
ALONE = [(0, 0, 0, 1)]
MODELS = {
    "stone_low": ("boulder_01", {"boulder_01": ALONE}),
    "stone_high": ("rock_moss_set_01", {"rock04": ALONE}),
    "stone_small": ("rock_07", {"rock_07": ALONE}),
    "stump": ("tree_stump_01", {"stump_01": ALONE}),
    "trunk": ("dead_tree_trunk", {"trunk": ALONE}),
    "roots": ("pine_roots", {"roots_b": ALONE}),
    "twigs": ("dry_branches_medium_01", {
        "_a": [(0, 0, 20, 1)], "_b": [(0.5, 0.25, 95, 1)], "_c": [(-0.45, 0.4, 150, 1), (0.1, -0.6, 60, 0.7)]}),
    "fern_wide": ("fern_02", {"_b": ALONE}),
    "fern_low": ("fern_02", {"_c": ALONE}),
    "shrub_a": ("searsia_lucida", {"lucida_b": ALONE}),
    "shrub_b": ("searsia_lucida", {"lucida_c": [(0, 0, 0, 1), (0.75, 0.3, 140, 0.8)]}),
    "nettles": ("nettle_plant", {
        "tall_a": [(0, 0, 0, 2.6), (0.42, 0.2, 130, 2.2)], "tall_b": [(-0.3, 0.26, 200, 2.4), (0.1, -0.4, 80, 2.5)],
        "medium_a": [(0.25, -0.1, 300, 2.6), (-0.42, -0.2, 40, 2.3)], "medium_b": [(-0.05, 0.45, 10, 2.5)]}),
}
# What a plant lets through of the light on its other side.
THIN = {"searsia_lucida_leaves": 0.45, "searsia_lucida_twigs": 0.1, "fern_02": 0.4, "nettle_plant": 0.4, "twigs": 0.2}


class Scan:
    def __init__(self, folder):
        [path] = folder.glob("*.gltf")
        self.folder, self.file = folder, json.loads(path.read_text())
        self.data = (folder / self.file["buffers"][0]["uri"]).read_bytes()

    def read(self, index):
        accessor = self.file["accessors"][index]
        view = self.file["bufferViews"][accessor["bufferView"]]
        kind, wide = KINDS[accessor["componentType"]], WIDE[accessor["type"]]
        assert "byteStride" not in view or view["byteStride"] == wide * kind().itemsize
        start = view.get("byteOffset", 0) + accessor.get("byteOffset", 0)
        return np.frombuffer(self.data, kind, accessor["count"] * wide, start).reshape(-1, wide)

    def mesh(self, name):
        """Its parts by material, where its node stands taken away."""
        [node] = [n for n in self.file["nodes"] if "mesh" in n and n["name"].replace("_LOD0", "").endswith(name)]
        assert "rotation" not in node and "scale" not in node
        yield from self.parts(node["mesh"])

    def parts(self, mesh):
        """Material, places, normals, coordinates and triangles of each part of a mesh."""
        for part in self.file["meshes"][mesh]["primitives"]:
            has = part["attributes"]
            yield part["material"], *(self.read(has[k]) for k in ("POSITION", "NORMAL", "TEXCOORD_0")), self.read(part["indices"])

    def placed(self):
        """How each mesh of the scene is turned, where it is and its number."""
        def below(index, turned, moved):
            node = self.file["nodes"][index]
            assert "matrix" not in node
            x, y, z, w = node.get("rotation", (0, 0, 0, 1))
            own = np.array([[1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
                            [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
                            [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]])
            sizes = node.get("scale", (1, 1, 1))
            assert max(sizes) - min(sizes) < 1e-3
            moved = turned @ node.get("translation", (0, 0, 0)) + moved
            turned = turned @ own * sizes[0]
            if "mesh" in node:
                yield turned, moved, node["mesh"]
            for child in node.get("children", []):
                yield from below(child, turned, moved)
        for root in self.file["scenes"][self.file.get("scene", 0)]["nodes"]:
            yield from below(root, np.eye(3), np.zeros(3))

    def picture(self, info, quality, side=None):
        image = self.file["images"][self.file["textures"][info["index"]]["source"]]
        picture = Image.open(self.folder / image["uri"])
        # Their glTF files name a picture with holes and come with one without.
        if image["name"].endswith("_alpha"):
            [holes] = (self.folder / "textures").glob("*_alpha_*")
            picture.putalpha(Image.open(holes).convert("L"))
        if side and picture.width > side:
            picture = picture.resize((side, side * picture.height // picture.width), Image.LANCZOS)
        out = io.BytesIO()
        cut = picture.mode == "RGBA"
        picture.save(out, "PNG", optimize=True) if cut else picture.convert("RGB").save(out, "JPEG", quality=quality)
        return out.getvalue(), "image/png" if cut else "image/jpeg"


class File:
    def __init__(self):
        self.data, self.views, self.accessors = bytearray(), [], []

    def view(self, data, stride=None, target=None):
        self.data += b"\0" * (-len(self.data) % 4)
        view = dict(buffer=0, byteOffset=len(self.data), byteLength=len(data))
        view |= dict(byteStride=stride) if stride else {}
        view |= dict(target=target) if target else {}
        self.data += data
        self.views.append(view)
        return len(self.views) - 1

    def accessor(self, values, kind, normalized, padded=0, target=34962, **more):
        """`values` of one vertex take up a multiple of four bytes, with `padded` numbers after them."""
        component = {v: k for k, v in KINDS.items()} | {np.int8: 5120, np.int16: 5122}
        count, wide = values.shape
        full = np.concatenate([values, np.zeros((count, padded), values.dtype)], 1).astype(kind)
        stride = full.shape[1] * full.itemsize if target == 34962 else None
        self.accessors.append(dict(bufferView=self.view(full.tobytes(), stride, target), count=count,
                                   componentType=component[kind], type={v: k for k, v in WIDE.items()}[wide], **more)
                              | (dict(normalized=True) if normalized else {}))
        return len(self.accessors) - 1

    def save(self, path, rest):
        rest |= dict(asset=dict(version="2.0"), bufferViews=self.views, accessors=self.accessors)
        self.data += b"\0" * (-len(self.data) % 4)
        rest["buffers"] = [dict(byteLength=len(self.data))]
        text = json.dumps(rest, separators=(",", ":")).encode()
        text += b" " * (-len(text) % 4)
        whole = 28 + len(text) + len(self.data)
        path.write_bytes(struct.pack("<4sII", b"glTF", 2, whole) + struct.pack("<I4s", len(text), b"JSON") + text
                         + struct.pack("<I4s", len(self.data), b"BIN\0") + self.data)


def make(name, scan_name, pieces, folder):
    scan = Scan(folder / scan_name)
    parts = {}
    for piece, places in pieces.items():
        for material, at, normal, uv, index in scan.mesh(piece):
            for x, z, turn, size in places:
                s, c = np.sin(np.radians(turn)), np.cos(np.radians(turn))
                turned = np.array([[c, 0, s], [0, 1, 0], [-s, 0, c]])
                parts.setdefault(material, []).append(
                    (at @ turned.T * size + [x, 0, z], normal @ turned.T, uv, index.ravel()))
    write(HERE / "models" / f"{name}.glb", scan, parts, THIN)


def write(path, scan, parts, thins={}, metals=False, side=None):
    """`parts` are places, normals, coordinates and triangles by the number of their material in the scan. `side` is
    how many pixels its pictures have along theirs at most."""
    name, scan_name = path.stem, scan.folder.name
    out, primitives, triangles = File(), [], 0
    everything = np.concatenate([p[0] for some in parts.values() for p in some])
    low, high = everything.min(0), everything.max(0)
    size = float((high - low).max())
    for number, some in enumerate(parts.values()):
        starts = np.cumsum([0] + [len(p[0]) for p in some])
        at, normal, uv = (np.concatenate([p[k] for p in some]) for k in range(3))
        index = np.concatenate([p[3].astype(np.uint32) + start for p, start in zip(some, starts)])
        at = np.round((at - low) / size * 65535).astype(np.uint16)
        normal = np.round(normal / np.linalg.norm(normal, axis=1, keepdims=True).clip(1e-9) * 127).astype(np.int8)
        whole = uv.min() >= 0 and uv.max() <= 1
        uv = np.round(uv * 65535) if whole else uv
        primitives.append(dict(material=number, indices=out.accessor(
            index[:, None], np.uint16 if len(at) < 65536 else np.uint32, False, target=34963), attributes=dict(
            POSITION=out.accessor(at, np.uint16, True, 1, min=(at.min(0) / 65535).tolist(), max=(at.max(0) / 65535).tolist()),
            NORMAL=out.accessor(normal, np.int8, True, 1),
            TEXCOORD_0=out.accessor(uv, np.uint16 if whole else np.float32, whole))))
        triangles += len(index) // 3
    images, materials = [], []

    def texture(info, quality):
        data, mime = scan.picture(info, quality, side)
        images.append(dict(bufferView=out.view(data), mimeType=mime))
        return dict(index=len(images) - 1)

    for index in parts:
        old = scan.file["materials"][index]
        pbr = old["pbrMetallicRoughness"]
        color = texture(pbr["baseColorTexture"], 86)
        new = dict(name=old["name"], doubleSided=old.get("doubleSided", False), pbrMetallicRoughness=dict(
            baseColorTexture=color, metallicFactor=pbr.get("metallicFactor", 1) if metals else 0,
            roughnessFactor=pbr.get("roughnessFactor", 1)))
        # The bristles of a broom have neither.
        if "normalTexture" in old:
            new["normalTexture"] = texture(old["normalTexture"], 88)
        if "metallicRoughnessTexture" in pbr:
            new["pbrMetallicRoughness"]["metallicRoughnessTexture"] = texture(pbr["metallicRoughnessTexture"], 80)
        if "occlusionTexture" in old:
            new["occlusionTexture"] = new["pbrMetallicRoughness"]["metallicRoughnessTexture"]
        thin = thins.get(scan_name) or next((v for k, v in thins.items() if k in old["name"]), None)
        if old.get("alphaMode") == "MASK" or old.get("alphaMode") == "BLEND" and (metals or thin):
            new |= dict(alphaMode="MASK", alphaCutoff=old.get("alphaCutoff", 0.5))
        if thin:
            new["extensions"] = dict(KHR_materials_diffuse_transmission=dict(
                diffuseTransmissionFactor=thin, diffuseTransmissionColorTexture=color))
            new["doubleSided"] = True
        materials.append(new)
    out.save(path, dict(
        extensionsUsed=["KHR_mesh_quantization", "KHR_materials_diffuse_transmission"],
        extensionsRequired=["KHR_mesh_quantization"], scene=0, scenes=[dict(nodes=[0])],
        nodes=[dict(name=name, mesh=0, translation=low.tolist(), scale=[size] * 3)],
        meshes=[dict(name=name, primitives=primitives)], materials=materials, images=images,
        textures=[dict(source=i, sampler=0) for i in range(len(images))], samplers=[dict(magFilter=9729, minFilter=9987)]))
    length = (path).stat().st_size
    print(f"{name}: {triangles} triangles, {length / 1e6:.1f} MB, {np.round(high - low, 2).tolist()} m")


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    for name, (scan, pieces) in MODELS.items():
        if len(sys.argv) == 2 or name in sys.argv[2:]:
            make(name, scan, pieces, Path(sys.argv[1]))
