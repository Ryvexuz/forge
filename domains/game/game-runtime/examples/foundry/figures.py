"""Makes figures of our own naming, looking towards -Z, out of those of Microsoft Rocketbox.

`Figure` reads a GLB that `platform/model-import` made of an FBX file of that library, and `Take` the movement in
one. A figure keeps the joints of body and fingers under names of ours, gets joints for what it carries, other
colours and things to wear, and is written with all of its movements into one file.
"""

import io
import json
import math
import struct
from pathlib import Path

import numpy as np
from PIL import Image

KINDS = {"SCALAR": 1, "VEC2": 2, "VEC3": 3, "VEC4": 4, "MAT4": 16}
CODES = {5121: "u1", 5123: "<u2", 5125: "<u4", 5126: "<f4"}


def our_name(name):
    """Our name of a joint of theirs. None for those that go into the next one above."""
    name = name.removeprefix("Bip01").strip()
    plain = {"": "hips", "Pelvis": "pelvis", "Spine": "spine", "Spine1": "spine1", "Spine2": "chest", "Neck": "neck", "Head": "head"}
    if name in plain:
        return plain[name]
    side, _, part = name.partition(" ")
    if side not in ("L", "R"):
        return None
    limbs = {"Thigh": "thigh", "Calf": "calf", "Foot": "foot", "Toe0": "toe", "Clavicle": "shoulder", "UpperArm": "upperarm",
             "Forearm": "forearm", "Hand": "hand"}
    if part.startswith("Finger"):
        numbers = part.removeprefix("Finger")
        return f"finger{numbers[0]}{numbers[1:] or 0}.{side.lower()}"
    return f"{limbs[part]}.{side.lower()}" if part in limbs else None


# Turns


def matrix(q):
    x, y, z, w = np.moveaxis(np.asarray(q, float), -1, 0)
    rows = [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w), 2 * (x * y + z * w), 1 - 2 * (x * x + z * z),
            2 * (y * z - x * w), 2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]
    return np.stack(rows, -1).reshape(*np.shape(x), 3, 3)


def quaternion(m):
    """The largest part first, so that nothing is lost near half a turn."""
    m = np.asarray(m, float)
    t = [m[0, 0] + m[1, 1] + m[2, 2], m[0, 0], m[1, 1], m[2, 2]]
    k = int(np.argmax(t))
    if k == 0:
        s = 2 * math.sqrt(1 + t[0])
        q = [(m[2, 1] - m[1, 2]) / s, (m[0, 2] - m[2, 0]) / s, (m[1, 0] - m[0, 1]) / s, s / 4]
    else:
        i, j, l = [(0, 1, 2), (1, 2, 0), (2, 0, 1)][k - 1]
        s = 2 * math.sqrt(max(1e-12, 1 + m[i, i] - m[j, j] - m[l, l]))
        q = [0, 0, 0, (m[l, j] - m[j, l]) / s]
        q[i], q[j], q[l] = s / 4, (m[j, i] + m[i, j]) / s, (m[l, i] + m[i, l]) / s
    return np.array(q) / np.linalg.norm(q)


def about(axis, degrees):
    a = math.radians(degrees)
    x, y, z = np.asarray(axis, float) / np.linalg.norm(axis)
    k = np.array([[0, -z, y], [z, 0, -x], [-y, x, 0]])
    return np.eye(3) + math.sin(a) * k + (1 - math.cos(a)) * k @ k


def angles(m):
    """As `degrees` in a level has them: around x, then y, then z."""
    return [math.degrees(a) for a in (math.atan2(m[2, 1], m[2, 2]), math.asin(max(-1, min(1, -m[2, 0]))), math.atan2(m[1, 0], m[0, 0]))]


# Files


class File:
    def __init__(self, path):
        data = Path(path).read_bytes()
        size = struct.unpack_from("<I", data, 12)[0]
        self.head, self.data = json.loads(data[20:20 + size]), data[28 + size:]
        self.above = {c: n for n, node in enumerate(self.head["nodes"]) for c in node.get("children", [])}

    def rows(self, number):
        entry = self.head["accessors"][number]
        view = self.head["bufferViews"][entry["bufferView"]]
        wide = KINDS[entry["type"]]
        start = view.get("byteOffset", 0) + entry.get("byteOffset", 0)
        rows = np.frombuffer(self.data, CODES[entry["componentType"]], entry["count"] * wide, start).reshape(-1, wide)
        if entry.get("normalized"):
            rows = rows / np.iinfo(rows.dtype).max
        return rows

    def bytes(self, view):
        view = self.head["bufferViews"][view]
        start = view.get("byteOffset", 0)
        return self.data[start:start + view["byteLength"]]

    def rest(self, number):
        node = self.head["nodes"][number]
        return matrix(node.get("rotation", [0, 0, 0, 1])), np.array(node.get("translation", [0, 0, 0]), float)

    def place(self, number):
        """Of a node in the model."""
        turned, at = self.rest(number)
        size = np.array(self.head["nodes"][number].get("scale", [1, 1, 1]), float)
        turned = turned * size
        if number in self.above:
            above, start = self.place(self.above[number])
            return above @ turned, above @ at + start
        return turned, at

    def facing(self):
        """What makes it look towards -Z. Files that were made before the converter did that look towards +Z."""
        left, right = (next(n for n, node in enumerate(self.head["nodes"]) if node["name"] == f"Bip01 {side} Thigh") for side in "LR")
        return np.diag([-1.0, 1.0, -1.0]) if self.place(left)[1][0] > self.place(right)[1][0] else np.eye(3)


class Take:
    """A movement as turns of joints next to those above, and as places of the hips."""

    def __init__(self, path, rate=30):
        file = File(path)
        # How high the hips of their women and men are when they stand.
        self.tall = 0.923 if Path(path).name.startswith("f_") else 0.895
        movement = file.head["animations"][0]
        tracks = {}
        for channel in movement["channels"]:
            sampler = movement["samplers"][channel["sampler"]]
            name = file.head["nodes"][channel["target"]["node"]]["name"]
            tracks[name, channel["target"]["path"]] = (file.rows(sampler["input"])[:, 0], file.rows(sampler["output"]).astype(float))
        self.seconds = max(when[-1] for when, _ in tracks.values())
        count = max(2, round(self.seconds * rate) + 1)
        self.times = np.linspace(0, self.seconds, count)
        self.turns, self.hips = {}, None
        for number, node in enumerate(file.head["nodes"]):
            ours = our_name(node["name"]) if node["name"].startswith("Bip01") else None
            if not ours:
                continue
            turned, at = file.rest(number)
            when, rows = tracks.get((node["name"], "rotation"), (np.zeros(1), quaternion(turned)[None]))
            self.turns[ours] = matrix(between(when, rows, self.times, True))
            if ours == "hips":
                when, rows = tracks.get((node["name"], "translation"), (np.zeros(1), at[None]))
                self.hips = between(when, rows, self.times)
        # All of it looks towards -Z from here on.
        about = file.facing()
        self.turns["hips"] = about @ self.turns["hips"]
        self.hips = self.hips @ about.T

    def copy(self):
        other = object.__new__(Take)
        other.tall, other.seconds, other.times, other.hips = self.tall, self.seconds, self.times.copy(), self.hips.copy()
        other.turns = {name: rows.copy() for name, rows in self.turns.items()}
        return other

    def part(self, start, end):
        """Some seconds of it."""
        keep = (self.times >= start - 1e-6) & (self.times <= end + 1e-6)
        self.times = self.times[keep] - self.times[keep][0]
        self.seconds = self.times[-1]
        self.hips = self.hips[keep]
        self.turns = {name: rows[keep] for name, rows in self.turns.items()}
        return self

    def on_the_spot(self):
        """Without the way that it goes. What sways within a step stays."""
        share = (self.times / self.seconds)[:, None]
        way = (self.hips[-1] - self.hips[0]) * [1, 0, 1]
        self.hips = self.hips - share * way
        self.hips -= self.hips.mean(0) * [1, 0, 1]
        return self

    def closed(self, seconds):
        """Goes over into its own start within the last seconds, so that it can go round."""
        late = np.clip((self.times - (self.seconds - seconds)) / seconds, 0, 1)
        late = late * late * (3 - 2 * late)
        self.hips = self.hips + late[:, None] * (self.hips[0] - self.hips[-1])
        for name, rows in self.turns.items():
            miss = quaternion(rows[-1].T @ rows[0])
            miss = miss if miss[3] >= 0 else -miss
            angle = 2 * math.degrees(math.acos(min(1, miss[3])))
            if angle > 1e-3:
                self.turns[name] = np.stack([r @ about(miss[:3], angle * s) for r, s in zip(rows, late)])
        return self

    def backwards(self):
        self.hips = self.hips[::-1].copy()
        self.turns = {name: rows[::-1].copy() for name, rows in self.turns.items()}
        return self

    def lasting(self, seconds):
        self.times = self.times * (seconds / self.seconds)
        self.seconds = seconds
        return self


def between(when, rows, times, turns=False):
    if turns:
        rows = rows.copy()
        for k in range(1, len(rows)):
            if rows[k] @ rows[k - 1] < 0:
                rows[k] = -rows[k]
    out = np.stack([np.interp(times, when, rows[:, k]) for k in range(rows.shape[1])], 1)
    return out / np.linalg.norm(out, axis=1, keepdims=True) if turns else out


class Figure:
    def __init__(self, path):
        file = File(path)
        head = file.head
        skin = head["skins"][0]
        body = next(n for n, node in enumerate(head["nodes"]) if "mesh" in node)
        facing = file.facing()
        turned, at = file.place(body)
        self.joints, self.turned, self.at, self.above = [], [], [], []
        back = file.rows(skin["inverseBindMatrices"]).reshape(-1, 4, 4).transpose(0, 2, 1).astype(float)
        put_on = {}
        # Where joints were when the skin was put on, which is not how the file leaves them standing.
        whole = np.eye(4)
        whole[:3, :3], whole[:3, 3] = turned, at
        for number, joint in enumerate(skin["joints"]):
            place = whole @ np.linalg.inv(back[number])
            pure, _ = np.linalg.qr(place[:3, :3])
            put_on[joint] = pure * np.sign(np.sum(pure * place[:3, :3], 0)), place[:3, 3]
        ours_of = {}

        def deep(node):
            return 0 if node not in file.above else 1 + deep(file.above[node])
        named = [(deep(n), n) for n, node in enumerate(head["nodes"]) if node["name"].startswith("Bip01") and our_name(node["name"])]
        for _, node in sorted(named):
            if node not in put_on:
                # The skin does not hang on it. It is where it is next to the first one below.
                below = next(n for n in head["nodes"][node]["children"] if n in put_on)
                own, move = file.rest(below)
                pure = put_on[below][0] @ own.T
                put_on[node] = pure, put_on[below][1] - pure @ move
            ours_of[node] = len(self.joints)
            self.joints.append(our_name(head["nodes"][node]["name"]))
            self.above.append(ours_of.get(file.above.get(node)))
            self.turned.append(facing @ put_on[node][0])
            self.at.append(facing @ put_on[node][1])

        def kept(joint):
            while joint is not None and joint not in ours_of:
                joint = file.above.get(joint)
            return ours_of.get(joint, 0)
        into = np.array([kept(joint) for joint in skin["joints"]])
        # The parts of the skin, one for each material.
        self.parts, self.looks, self.pictures = [], [], []
        spread = np.linalg.inv(turned).T
        for part in head["meshes"][head["nodes"][body]["mesh"]]["primitives"]:
            has = part["attributes"]
            normals = file.rows(has["NORMAL"]).astype(float) @ (facing @ spread).T
            weights = file.rows(has["WEIGHTS_0"]).astype(float)
            joints, weights = together(into[file.rows(has["JOINTS_0"])], weights)
            self.parts.append({
                "points": file.rows(has["POSITION"]).astype(float) @ (facing @ turned).T + facing @ at,
                "normals": normals / np.maximum(np.linalg.norm(normals, axis=1, keepdims=True), 1e-9),
                "uv": file.rows(has["TEXCOORD_0"]).astype(float), "joints": joints, "weights": weights,
                "faces": file.rows(part["indices"]).reshape(-1, 3).astype(int), "look": part["material"]})
        for look in head["materials"]:
            self.looks.append(json.loads(json.dumps(look)))
        for texture in head.get("textures", []):
            view = head["images"][texture["source"]]["bufferView"]
            self.pictures.append(Image.open(io.BytesIO(file.bytes(view))))
        self.stands = {}                # turns of joints that no movement has
        self.clips = []
        self.high = max(part["points"][:, 1].max() for part in self.parts)

    def number(self, joint):
        return self.joints.index(joint)

    def place(self, joint):
        return self.at[self.number(joint)]

    def next_to(self, joint):
        """How a joint is turned and where it is, next to the one above, as the skin was put on."""
        k = self.number(joint)
        above = self.above[k]
        if above is None:
            return self.turned[k], self.at[k]
        back = self.turned[above].T
        return back @ self.turned[k], back @ (self.at[k] - self.at[above])

    def joint(self, name, above, at):
        """One of our own, straight in the model."""
        self.joints.append(name)
        self.above.append(self.number(above))
        self.turned.append(np.eye(3))
        self.at.append(np.asarray(at, float))

    def wear(self, model):
        """Puts on what `shapes.py` built around the figure as it stands with its arms away from the body."""
        names = [node[0] for node in model.nodes]
        into = np.array([self.number(name) for name in names])
        together_ = {}
        for (_, look), part in model.parts.items():
            whole = together_.setdefault(look, [[] for _ in range(7)])
            first = sum(len(p) for p in whole[0])
            for k in range(7):
                whole[k] += [p + first for p in part[4]] if k == 4 else part[k]
        for name, part in together_.items():
            points, normals, uv, _, faces, joints, weights = (np.concatenate(p) for p in part)
            look = model.looks[name]
            entry = {"name": look.name, "pbrMetallicRoughness": {
                "baseColorFactor": [*look.color, 1.0], "roughnessFactor": look.rough, "metallicFactor": look.metal}}
            if look.glow:
                entry["emissiveFactor"] = list(look.glow)
                entry["extensions"] = {"KHR_materials_emissive_strength": {"emissiveStrength": look.strength}}
            entry["theirs"] = look.picture
            self.looks.append(entry)
            self.parts.append({"points": points, "normals": normals, "uv": uv, "joints": into[joints.astype(int)],
                               "weights": weights.astype(float), "faces": faces.reshape(-1, 3).astype(int),
                               "look": len(self.looks) - 1})

    # Movements

    def clip(self, name, take):
        tracks = {}
        rise = self.place("hips")[1]
        tracks["hips", "translation"] = take.hips * (rise / take.tall)
        for joint, rows in take.turns.items():
            if joint in self.joints and not joint.startswith("finger"):
                tracks[joint, "rotation"] = rows
        self.clips.append((name, take.times, tracks))

    def hold(self, name, seconds, moves, keys):
        """Moves the joints of our own. `moves` has a function of the share of the time for each of them, which says
        how far it is from its place and how it is turned, straight in the model as the figure stands."""
        tracks, shares = {}, np.linspace(0, 1, keys)
        for joint, move in moves.items():
            above = self.above[self.number(joint)]
            back = self.turned[above].T
            states = [move(s) for s in shares]
            tracks[joint, "translation"] = np.stack([back @ (self.place(joint) + s[0] - self.at[above]) for s in states])
            tracks[joint, "rotation"] = np.stack([back @ s[1] for s in states])
        self.clips.append((name, shares * seconds, tracks))

    def pose(self, take, number):
        """Where all joints are in one picture of a movement."""
        turned, at = [None] * len(self.joints), [None] * len(self.joints)
        for k, joint in enumerate(self.joints):
            own, move = self.next_to(joint)
            own = self.stands.get(joint, own)
            own = take.turns[joint][number] if joint in take.turns and not joint.startswith("finger") else own
            if self.above[k] is None:
                turned[k], at[k] = own, take.hips[number] * (self.place("hips")[1] / take.tall)
            else:
                a = self.above[k]
                turned[k], at[k] = turned[a] @ own, turned[a] @ move + at[a]
        return dict(zip(self.joints, at)), dict(zip(self.joints, turned))

    def reach(self, take, end, joint, at, turned, elbow):
        """Turns an arm so that its hand is at a place next to a joint of our own, in every picture of a movement. `end`
        is `l` or `r`, `turned` the hand next to that joint, and the elbow points to `elbow`, as the figure stands."""
        arm, fore, hand = (f"{part}.{end}" for part in ("upperarm", "forearm", "hand"))
        long = [np.linalg.norm(self.next_to(part)[1]) for part in (fore, hand)]
        rows = {part: [] for part in (arm, fore, hand)}
        own = self.next_to(joint)
        above = self.joints[self.above[self.number(joint)]]
        shoulder = self.joints[self.above[self.number(arm)]]
        for number in range(len(take.times)):
            places, turns = self.pose(take, number)
            base = turns[above] @ own[0]
            goal, final = places[above] + turns[above] @ own[1] + base @ at, base @ turned
            top = places[arm]
            way = goal - top
            far = min(np.linalg.norm(way), 0.995 * sum(long))
            way = way / np.linalg.norm(way)
            out = base @ np.asarray(elbow, float)
            out = out - way * (out @ way)
            out /= np.linalg.norm(out)
            along = (long[0] ** 2 - long[1] ** 2 + far ** 2) / (2 * far)
            bend = top + way * along + out * math.sqrt(max(0, long[0] ** 2 - along ** 2))
            first, second = (bend - top) / long[0], (top + way * far - bend) / long[1]
            # Joints run along x, and elbows bend around z, towards -y.
            aside = -(second - first * (second @ first))
            aside /= np.linalg.norm(aside)
            z = np.cross(first, aside)
            upper = np.stack([first, aside, z], 1)
            lower = np.stack([second, np.cross(z, second), z], 1)
            # Half of what the wrist would have to twist goes into the forearm.
            twist = quaternion((lower @ self.next_to(hand)[0]).T @ final)
            twist = math.degrees(2 * math.atan2(twist[0], twist[3]))
            twist = (twist + 180) % 360 - 180
            lower = lower @ about((1, 0, 0), twist / 2)
            rows[arm].append(turns[shoulder].T @ upper)
            rows[fore].append(upper.T @ lower)
            rows[hand].append(lower.T @ final)
        for part, turns in rows.items():
            take.turns[part] = np.stack(turns)

    # The file

    def save(self, path, sides=(1024, 512, 1024)):
        """`sides` are the longest of pictures of colour, of roughness and of relief."""
        data, views, accessors = bytearray(), [], []

        def put(raw, target=None):
            while len(data) % 4:
                data.append(0)
            views.append({"buffer": 0, "byteOffset": len(data), "byteLength": len(raw)})
            if target:
                views[-1]["target"] = target
            data.extend(raw)
            return len(views) - 1

        def store(rows, kind, component, bounds=False, target=None):
            raw = np.ascontiguousarray(rows).astype(CODES[component])
            entry = {"bufferView": put(raw.tobytes(), target), "componentType": component, "count": len(raw), "type": kind}
            if bounds:
                flat = raw.reshape(len(raw), -1)
                entry["min"], entry["max"] = [float(x) for x in flat.min(0)], [float(x) for x in flat.max(0)]
            accessors.append(entry)
            return len(accessors) - 1

        images, textures, known = [], [], {}

        def picture(number, kind):
            if (number, kind) not in known:
                image = self.pictures[number]
                clear = kind == 0 and image.mode == "RGBA" and image.getextrema()[3][0] < 250
                image = image.convert("RGBA" if clear else "RGB")
                shrink = sides[kind] / max(image.size)
                if shrink < 1:
                    image = image.resize([max(4, round(s * shrink)) for s in image.size], Image.LANCZOS)
                out = io.BytesIO()
                if clear:
                    image.save(out, "PNG", optimize=True)
                else:
                    image.save(out, "JPEG", quality=(88, 82, 93)[kind], subsampling=0 if kind == 2 else 2, optimize=True)
                images.append({"bufferView": put(out.getvalue()), "mimeType": "image/png" if clear else "image/jpeg"})
                textures.append({"source": len(images) - 1, "sampler": 0})
                known[number, kind] = len(textures) - 1
            return {"index": known[number, kind]}

        def ours(name):
            if name not in known:
                images.append({"uri": f"../textures/{name}"})
                textures.append({"source": len(images) - 1, "sampler": 0})
                known[name] = len(textures) - 1
            return {"index": known[name]}

        materials, used = [], {part["look"] for part in self.parts}
        for number, look in enumerate(self.looks):
            look = json.loads(json.dumps(look))
            base = look["pbrMetallicRoughness"]
            theirs = look.pop("theirs", None)
            if number in used:
                for place, key, kind in ((base, "baseColorTexture", 0), (base, "metallicRoughnessTexture", 1), (look, "normalTexture", 2)):
                    if key in place:
                        place[key] = place[key] | picture(place[key]["index"], kind)
                if theirs:
                    base["baseColorTexture"], base["metallicRoughnessTexture"] = ours(f"{theirs}_color.jpg"), ours(f"{theirs}_rough.jpg")
                    look["occlusionTexture"], look["normalTexture"] = ours(f"{theirs}_rough.jpg"), ours(f"{theirs}_normal.jpg")
            materials.append(look)
        order = sorted(used)
        materials = [materials[k] for k in order]
        primitives = []
        for part in self.parts:
            wide = len(part["points"]) > 65535
            attributes = {"POSITION": store(part["points"], "VEC3", 5126, True, 34962), "NORMAL": store(part["normals"], "VEC3", 5126, False, 34962),
                          "TEXCOORD_0": store(part["uv"], "VEC2", 5126, False, 34962), "JOINTS_0": store(part["joints"], "VEC4", 5121, False, 34962),
                          "WEIGHTS_0": store(part["weights"], "VEC4", 5126, False, 34962)}
            primitives.append({"attributes": attributes, "material": order.index(part["look"]),
                               "indices": store(part["faces"].reshape(-1), "SCALAR", 5125 if wide else 5123, False, 34963)})
        nodes = []
        for joint in self.joints:
            turned, at = self.next_to(joint)
            nodes.append({"name": joint, "translation": [float(x) for x in at],
                          "rotation": [float(x) for x in quaternion(self.stands.get(joint, turned))]})
        for k, above in enumerate(self.above):
            if above is not None:
                nodes[above].setdefault("children", []).append(k)
        back = np.tile(np.eye(4), (len(self.joints), 1, 1))
        for k in range(len(self.joints)):
            back[k, :3, :3] = self.turned[k].T
            back[k, :3, 3] = -self.turned[k].T @ self.at[k]
        head = {"asset": {"version": "2.0", "generator": "figures.py", "copyright": "Microsoft Rocketbox, (c) Microsoft Corporation, MIT"},
                "scene": 0, "scenes": [{"nodes": [self.above.index(None), len(nodes)]}],
                "skins": [{"joints": list(range(len(nodes))), "inverseBindMatrices": store(back.transpose(0, 2, 1).reshape(-1, 16), "MAT4", 5126)}],
                "meshes": [{"name": "figure", "primitives": primitives}], "materials": materials, "animations": []}
        nodes.append({"name": "figure", "mesh": 0, "skin": 0})
        for name, times, tracks in self.clips:
            when = {len(times): store(times[:, None], "SCALAR", 5126, True)}
            samplers, channels = [], []
            for (joint, kind), rows in tracks.items():
                if kind == "rotation":
                    rows = np.stack([quaternion(r) for r in rows])
                    for k in range(1, len(rows)):
                        if rows[k] @ rows[k - 1] < 0:
                            rows[k] = -rows[k]
                samplers.append({"input": when[len(times)], "interpolation": "LINEAR", "output": store(rows, f"VEC{rows.shape[1]}", 5126)})
                channels.append({"sampler": len(samplers) - 1, "target": {"node": self.number(joint), "path": kind}})
            head["animations"].append({"name": name, "samplers": samplers, "channels": channels})
        extra = {key for m in materials for key in m.get("extensions", {})}
        if extra:
            head["extensionsUsed"] = sorted(extra)
        while len(data) % 4:
            data.append(0)
        head.update({"nodes": nodes, "samplers": [{"magFilter": 9729, "minFilter": 9987}], "textures": textures, "images": images,
                     "buffers": [{"byteLength": len(data)}], "bufferViews": views, "accessors": accessors})
        text = json.dumps(head, separators=(",", ":")).encode()
        text += b" " * (-len(text) % 4)
        Path(path).write_bytes(struct.pack("<4sII", b"glTF", 2, 28 + len(text) + len(data)) + struct.pack("<I4s", len(text), b"JSON")
                               + text + struct.pack("<I4s", len(data), b"BIN\0") + bytes(data))
        return sum(len(part["faces"]) for part in self.parts)


def together(joints, weights):
    """Shares of the same joint become one."""
    joints, weights = joints.copy(), weights.copy()
    for a in range(3):
        for b in range(a + 1, 4):
            same = joints[:, a] == joints[:, b]
            weights[same, a] += weights[same, b]
            weights[same, b] = 0
    joints[weights <= 0] = 0
    return joints, weights / np.maximum(weights.sum(1, keepdims=True), 1e-9)
