#!/usr/bin/env python3
"""Deterministic generator for the original Broadsword Forge Atelier USD test fixture.

This script authors an independent, from-scratch multi-layer OpenUSD stage ("Forge Atelier")
for testing Forge's pure-Rust and Pixar-native USD loaders without any third-party assets.

Usage:
    python3 generate_original_stage.py          # (re)generate all fixture .usda files
    python3 generate_original_stage.py --check  # verify committed files match generator output
"""

from __future__ import annotations

import argparse
import hashlib
import math
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple


Vec3 = Tuple[float, float, float]
Vec2 = Tuple[float, float]


@dataclass
class MeshData:
    name: str
    points: List[Vec3]
    face_vertex_counts: List[int]
    face_vertex_indices: List[int]
    normals: List[Vec3]
    uvs: List[Vec2]
    material: Optional[str] = None
    translate: Optional[Vec3] = None
    rotate_xyz: Optional[Vec3] = None
    scale: Optional[Vec3] = None
    double_sided: bool = False

    @property
    def vertex_count(self) -> int:
        return len(self.points)

    @property
    def face_count(self) -> int:
        return len(self.face_vertex_counts)

    @property
    def triangle_count(self) -> int:
        return sum(c - 2 for c in self.face_vertex_counts)


@dataclass
class PrimNode:
    name: str
    prim_type: str = "Xform"
    translate: Optional[Vec3] = None
    rotate_xyz: Optional[Vec3] = None
    scale: Optional[Vec3] = None
    matrix: Optional[Tuple[Tuple[float, ...], ...]] = None
    material: Optional[str] = None
    meshes: List[MeshData] = field(default_factory=list)
    children: List["PrimNode"] = field(default_factory=list)


# ---------------------------------------------------------------------------
# Procedural geometry builders (100% original, deterministic math)
# ---------------------------------------------------------------------------


def _normalize(v: Vec3) -> Vec3:
    length = math.sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
    if length < 1e-12:
        return (0.0, 1.0, 0.0)
    return (v[0] / length, v[1] / length, v[2] / length)


def _fmt_f(v: float) -> str:
    if abs(v) < 1e-12:
        v = 0.0
    s = f"{v:.6f}".rstrip("0").rstrip(".")
    return "0" if s in ("", "-0") else s


def make_grid_box(
    name: str,
    sx: float,
    sy: float,
    sz: float,
    nx: int = 2,
    ny: int = 2,
    nz: int = 2,
    cx: float = 0.0,
    cy: float = 0.0,
    cz: float = 0.0,
    material: Optional[str] = None,
    translate: Optional[Vec3] = None,
    rotate_xyz: Optional[Vec3] = None,
    scale: Optional[Vec3] = None,
) -> MeshData:
    """Closed subdivided rectangular box using quads."""
    hx, hy, hz = sx * 0.5, sy * 0.5, sz * 0.5
    points: List[Vec3] = []
    normals: List[Vec3] = []
    uvs: List[Vec2] = []
    counts: List[int] = []
    indices: List[int] = []

    # Six faces: (origin_fn, u_steps, v_steps, normal)
    faces = [
        # +Z front
        (lambda u, v: (cx - hx + u * sx, cy - hy + v * sy, cz + hz), nx, ny, (0.0, 0.0, 1.0)),
        # -Z back
        (lambda u, v: (cx + hx - u * sx, cy - hy + v * sy, cz - hz), nx, ny, (0.0, 0.0, -1.0)),
        # +X right
        (lambda u, v: (cx + hx, cy - hy + v * sy, cz + hz - u * sz), nz, ny, (1.0, 0.0, 0.0)),
        # -X left
        (lambda u, v: (cx - hx, cy - hy + v * sy, cz - hz + u * sz), nz, ny, (-1.0, 0.0, 0.0)),
        # +Y top
        (lambda u, v: (cx - hx + u * sx, cy + hy, cz + hz - v * sz), nx, nz, (0.0, 1.0, 0.0)),
        # -Y bottom
        (lambda u, v: (cx - hx + u * sx, cy - hy, cz - hz + v * sz), nx, nz, (0.0, -1.0, 0.0)),
    ]

    for fn, su, sv, nrm in faces:
        base = len(points)
        for j in range(sv + 1):
            v = j / sv
            for i in range(su + 1):
                u = i / su
                points.append(fn(u, v))
                normals.append(nrm)
                uvs.append((u, v))
        row = su + 1
        for j in range(sv):
            for i in range(su):
                i0 = base + j * row + i
                i1 = i0 + 1
                i2 = i0 + row + 1
                i3 = i0 + row
                counts.append(4)
                indices.extend([i0, i1, i2, i3])

    return MeshData(
        name=name,
        points=points,
        face_vertex_counts=counts,
        face_vertex_indices=indices,
        normals=normals,
        uvs=uvs,
        material=material,
        translate=translate,
        rotate_xyz=rotate_xyz,
        scale=scale,
    )


def make_prism(
    name: str,
    radius_bottom: float,
    radius_top: float,
    height: float,
    sides: int,
    rings: int = 2,
    cap_bottom: bool = True,
    cap_top: bool = True,
    cy: float = 0.0,
    material: Optional[str] = None,
    translate: Optional[Vec3] = None,
    rotate_xyz: Optional[Vec3] = None,
    scale: Optional[Vec3] = None,
    double_sided: bool = False,
) -> MeshData:
    """N-sided cylinder/frustum with optional polygonal (n-gon) end caps."""
    points: List[Vec3] = []
    normals: List[Vec3] = []
    uvs: List[Vec2] = []
    counts: List[int] = []
    indices: List[int] = []

    y0 = cy - height * 0.5
    slope = (radius_bottom - radius_top) / max(height, 1e-6)

    # Side rings
    for r in range(rings + 1):
        t = r / rings
        y = y0 + t * height
        rad = radius_bottom + (radius_top - radius_bottom) * t
        for s in range(sides):
            ang = 2.0 * math.pi * s / sides
            ca, sa = math.cos(ang), math.sin(ang)
            points.append((rad * ca, y, rad * sa))
            normals.append(_normalize((ca, slope, sa)))
            uvs.append((s / sides, t))

    for r in range(rings):
        row0 = r * sides
        row1 = (r + 1) * sides
        for s in range(sides):
            sn = (s + 1) % sides
            counts.append(4)
            indices.extend([row0 + s, row0 + sn, row1 + sn, row1 + s])

    # Top n-gon cap (+Y)
    if cap_top and radius_top > 1e-6:
        base = len(points)
        y_top = y0 + height
        for s in range(sides):
            # Reverse angle order so winding faces +Y
            ang = -2.0 * math.pi * s / sides
            ca, sa = math.cos(ang), math.sin(ang)
            points.append((radius_top * ca, y_top, radius_top * sa))
            normals.append((0.0, 1.0, 0.0))
            uvs.append((0.5 + 0.5 * ca, 0.5 + 0.5 * sa))
        counts.append(sides)
        indices.extend(range(base, base + sides))

    # Bottom n-gon cap (-Y)
    if cap_bottom and radius_bottom > 1e-6:
        base = len(points)
        for s in range(sides):
            ang = 2.0 * math.pi * s / sides
            ca, sa = math.cos(ang), math.sin(ang)
            points.append((radius_bottom * ca, y0, radius_bottom * sa))
            normals.append((0.0, -1.0, 0.0))
            uvs.append((0.5 + 0.5 * ca, 0.5 + 0.5 * sa))
        counts.append(sides)
        indices.extend(range(base, base + sides))

    return MeshData(
        name=name,
        points=points,
        face_vertex_counts=counts,
        face_vertex_indices=indices,
        normals=normals,
        uvs=uvs,
        material=material,
        translate=translate,
        rotate_xyz=rotate_xyz,
        scale=scale,
        double_sided=double_sided,
    )


def make_torus(
    name: str,
    major_r: float,
    minor_r: float,
    major_segs: int = 12,
    minor_segs: int = 8,
    cy: float = 0.0,
    material: Optional[str] = None,
    translate: Optional[Vec3] = None,
) -> MeshData:
    """Closed quad torus in XZ plane."""
    points: List[Vec3] = []
    normals: List[Vec3] = []
    uvs: List[Vec2] = []
    counts: List[int] = []
    indices: List[int] = []

    for i in range(major_segs):
        u = i / major_segs
        theta = 2.0 * math.pi * u
        ct, st = math.cos(theta), math.sin(theta)
        for j in range(minor_segs):
            v = j / minor_segs
            phi = 2.0 * math.pi * v
            cp, sp = math.cos(phi), math.sin(phi)
            r = major_r + minor_r * cp
            points.append((r * ct, cy + minor_r * sp, r * st))
            normals.append(_normalize((cp * ct, sp, cp * st)))
            uvs.append((u, v))

    for i in range(major_segs):
        inext = (i + 1) % major_segs
        for j in range(minor_segs):
            jnext = (j + 1) % minor_segs
            i0 = i * minor_segs + j
            i1 = inext * minor_segs + j
            i2 = inext * minor_segs + jnext
            i3 = i * minor_segs + jnext
            counts.append(4)
            indices.extend([i0, i1, i2, i3])

    return MeshData(
        name=name,
        points=points,
        face_vertex_counts=counts,
        face_vertex_indices=indices,
        normals=normals,
        uvs=uvs,
        material=material,
        translate=translate,
    )


def make_geodesic_octahedron(
    name: str,
    radius: float,
    subdivisions: int = 2,
    cy: float = 0.0,
    material: Optional[str] = None,
    translate: Optional[Vec3] = None,
) -> MeshData:
    """Pure-triangle subdivided octahedron."""
    verts: List[Vec3] = [
        (1.0, 0.0, 0.0),
        (-1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0),
        (0.0, -1.0, 0.0),
        (0.0, 0.0, 1.0),
        (0.0, 0.0, -1.0),
    ]
    tris: List[Tuple[int, int, int]] = [
        (0, 2, 4),
        (4, 2, 1),
        (1, 2, 5),
        (5, 2, 0),
        (4, 3, 0),
        (1, 3, 4),
        (5, 3, 1),
        (0, 3, 5),
    ]

    for _ in range(subdivisions):
        edge_mid: Dict[Tuple[int, int], int] = {}
        new_tris: List[Tuple[int, int, int]] = []

        def midpoint(a: int, b: int) -> int:
            key = (a, b) if a < b else (b, a)
            if key in edge_mid:
                return edge_mid[key]
            va, vb = verts[a], verts[b]
            vm = _normalize(((va[0] + vb[0]) * 0.5, (va[1] + vb[1]) * 0.5, (va[2] + vb[2]) * 0.5))
            idx = len(verts)
            verts.append(vm)
            edge_mid[key] = idx
            return idx

        for a, b, c in tris:
            ab = midpoint(a, b)
            bc = midpoint(b, c)
            ca = midpoint(c, a)
            new_tris.extend([(a, ab, ca), (b, bc, ab), (c, ca, bc), (ab, bc, ca)])
        tris = new_tris

    points = [(v[0] * radius, v[1] * radius + cy, v[2] * radius) for v in verts]
    normals = list(verts)
    uvs = [
        (0.5 + math.atan2(v[2], v[0]) / (2.0 * math.pi), 0.5 + math.asin(max(-1.0, min(1.0, v[1]))) / math.pi)
        for v in verts
    ]
    counts = [3] * len(tris)
    indices: List[int] = []
    for a, b, c in tris:
        indices.extend([a, b, c])

    return MeshData(
        name=name,
        points=points,
        face_vertex_counts=counts,
        face_vertex_indices=indices,
        normals=normals,
        uvs=uvs,
        material=material,
        translate=translate,
    )


def make_extruded_polygon(
    name: str,
    profile_xy: Sequence[Vec2],
    depth: float,
    material: Optional[str] = None,
    translate: Optional[Vec3] = None,
    rotate_xyz: Optional[Vec3] = None,
) -> MeshData:
    """Convex 2D polygon extruded along Z (front/back n-gon caps + side quads)."""
    n = len(profile_xy)
    hz = depth * 0.5
    points: List[Vec3] = []
    normals: List[Vec3] = []
    uvs: List[Vec2] = []
    counts: List[int] = []
    indices: List[int] = []

    min_x = min(p[0] for p in profile_xy)
    max_x = max(p[0] for p in profile_xy)
    min_y = min(p[1] for p in profile_xy)
    max_y = max(p[1] for p in profile_xy)
    span_x = max(max_x - min_x, 1e-6)
    span_y = max(max_y - min_y, 1e-6)

    # Front cap (+Z)
    f_base = len(points)
    for x, y in profile_xy:
        points.append((x, y, hz))
        normals.append((0.0, 0.0, 1.0))
        uvs.append(((x - min_x) / span_x, (y - min_y) / span_y))
    counts.append(n)
    indices.extend(range(f_base, f_base + n))

    # Back cap (-Z, reversed winding)
    b_base = len(points)
    for x, y in reversed(profile_xy):
        points.append((x, y, -hz))
        normals.append((0.0, 0.0, -1.0))
        uvs.append(((x - min_x) / span_x, (y - min_y) / span_y))
    counts.append(n)
    indices.extend(range(b_base, b_base + n))

    # Side quads
    for i in range(n):
        x0, y0 = profile_xy[i]
        x1, y1 = profile_xy[(i + 1) % n]
        dx, dy = x1 - x0, y1 - y0
        nrm = _normalize((dy, -dx, 0.0))
        s_base = len(points)
        points.extend([(x0, y0, -hz), (x1, y1, -hz), (x1, y1, hz), (x0, y0, hz)])
        normals.extend([nrm, nrm, nrm, nrm])
        uvs.extend([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)])
        counts.append(4)
        indices.extend([s_base, s_base + 1, s_base + 2, s_base + 3])

    return MeshData(
        name=name,
        points=points,
        face_vertex_counts=counts,
        face_vertex_indices=indices,
        normals=normals,
        uvs=uvs,
        material=material,
        translate=translate,
        rotate_xyz=rotate_xyz,
    )


# ---------------------------------------------------------------------------
# USDA formatting helpers
# ---------------------------------------------------------------------------


def _format_xform_ops(
    indent: str,
    translate: Optional[Vec3] = None,
    rotate_xyz: Optional[Vec3] = None,
    scale: Optional[Vec3] = None,
    matrix: Optional[Tuple[Tuple[float, ...], ...]] = None,
) -> List[str]:
    lines: List[str] = []
    order: List[str] = []
    if matrix is not None:
        rows = ", ".join(
            "(" + ", ".join(_fmt_f(v) for v in row) + ")" for row in matrix
        )
        lines.append(f"{indent}matrix4d xformOp:transform = ( {rows} )")
        order.append('"xformOp:transform"')
    if translate is not None:
        lines.append(
            f"{indent}double3 xformOp:translate = ({_fmt_f(translate[0])}, {_fmt_f(translate[1])}, {_fmt_f(translate[2])})"
        )
        order.append('"xformOp:translate"')
    if rotate_xyz is not None:
        lines.append(
            f"{indent}float3 xformOp:rotateXYZ = ({_fmt_f(rotate_xyz[0])}, {_fmt_f(rotate_xyz[1])}, {_fmt_f(rotate_xyz[2])})"
        )
        order.append('"xformOp:rotateXYZ"')
    if scale is not None:
        lines.append(
            f"{indent}float3 xformOp:scale = ({_fmt_f(scale[0])}, {_fmt_f(scale[1])}, {_fmt_f(scale[2])})"
        )
        order.append('"xformOp:scale"')
    if order:
        lines.append(f"{indent}uniform token[] xformOpOrder = [{', '.join(order)}]")
    return lines


def _format_mesh(mesh: MeshData, indent: str, asset_root: str) -> List[str]:
    lines: List[str] = []
    if mesh.material is not None:
        lines.append(f'{indent}def Mesh "{mesh.name}" (')
        lines.append(f'{indent}    prepend apiSchemas = ["MaterialBindingAPI"]')
        lines.append(f"{indent})")
    else:
        lines.append(f'{indent}def Mesh "{mesh.name}"')
    lines.append(f"{indent}{{")
    inner = indent + "    "
    if mesh.double_sided:
        lines.append(f"{inner}uniform bool doubleSided = 1")
    lines.append(
        f"{inner}int[] faceVertexCounts = [{', '.join(str(c) for c in mesh.face_vertex_counts)}]"
    )
    lines.append(
        f"{inner}int[] faceVertexIndices = [{', '.join(str(i) for i in mesh.face_vertex_indices)}]"
    )
    pts_str = ", ".join(
        f"({_fmt_f(p[0])}, {_fmt_f(p[1])}, {_fmt_f(p[2])})" for p in mesh.points
    )
    lines.append(f"{inner}point3f[] points = [{pts_str}]")
    nrm_str = ", ".join(
        f"({_fmt_f(n[0])}, {_fmt_f(n[1])}, {_fmt_f(n[2])})" for n in mesh.normals
    )
    lines.append(f"{inner}normal3f[] normals = [{nrm_str}] (")
    lines.append(f'{inner}    interpolation = "vertex"')
    lines.append(f"{inner})")
    uv_str = ", ".join(f"({_fmt_f(u[0])}, {_fmt_f(u[1])})" for u in mesh.uvs)
    lines.append(f"{inner}texCoord2f[] primvars:st = [{uv_str}] (")
    lines.append(f'{inner}    interpolation = "vertex"')
    lines.append(f"{inner})")
    if mesh.material is not None:
        lines.append(f"{inner}rel material:binding = </{asset_root}/Looks/{mesh.material}>")
    lines.extend(_format_xform_ops(inner, mesh.translate, mesh.rotate_xyz, mesh.scale))
    lines.append(f"{indent}}}")
    return lines


def _format_prim_node(node: PrimNode, indent: str, asset_root: str) -> List[str]:
    lines: List[str] = []
    if node.material is not None:
        lines.append(f'{indent}def {node.prim_type} "{node.name}" (')
        lines.append(f'{indent}    prepend apiSchemas = ["MaterialBindingAPI"]')
        lines.append(f"{indent})")
    else:
        lines.append(f'{indent}def {node.prim_type} "{node.name}"')
    lines.append(f"{indent}{{")
    inner = indent + "    "
    if node.material is not None:
        lines.append(f"{inner}rel material:binding = </{asset_root}/Looks/{node.material}>")
    lines.extend(
        _format_xform_ops(inner, node.translate, node.rotate_xyz, node.scale, node.matrix)
    )
    for m in node.meshes:
        lines.extend(_format_mesh(m, inner, asset_root))
    for c in node.children:
        lines.extend(_format_prim_node(c, inner, asset_root))
    lines.append(f"{indent}}}")
    return lines


# ---------------------------------------------------------------------------
# Asset catalog (12 independently authored workshop/atelier assets)
# ---------------------------------------------------------------------------


@dataclass
class AssetVariantSpec:
    # Additional nodes/meshes authored inside this variant branch
    meshes: List[MeshData] = field(default_factory=list)
    children: List[PrimNode] = field(default_factory=list)
    material_overrides: Dict[str, str] = field(default_factory=dict)


@dataclass
class AssetSpec:
    filename: str
    root_name: str
    base_meshes: List[MeshData] = field(default_factory=list)
    base_children: List[PrimNode] = field(default_factory=list)
    variant_set_name: Optional[str] = None
    default_variant: Optional[str] = None
    variants: Dict[str, AssetVariantSpec] = field(default_factory=dict)
    root_material: Optional[str] = None

    def used_materials(self) -> List[str]:
        mats: List[str] = []

        def add(name: Optional[str]) -> None:
            if name is not None and name not in mats:
                mats.append(name)

        def walk_node(n: PrimNode) -> None:
            add(n.material)
            for m in n.meshes:
                add(m.material)
            for c in n.children:
                walk_node(c)

        add(self.root_material)
        for m in self.base_meshes:
            add(m.material)
        for c in self.base_children:
            walk_node(c)
        for vspec in self.variants.values():
            for m in vspec.meshes:
                add(m.material)
            for c in vspec.children:
                walk_node(c)
            for mat_name in vspec.material_overrides.values():
                add(mat_name)
        return sorted(mats)

    def count_for_variant(self, selected: Optional[str] = None) -> Tuple[int, int, int, int, int, int]:
        """Returns (prims_including_root, meshes, verts, faces, tris, materials)."""
        looks_mats = self.used_materials()
        # root + Looks scope + (Material + PreviewSurface Shader) per used material
        prims = 1 + (1 + 2 * len(looks_mats) if looks_mats else 0)
        meshes = 0
        verts = 0
        faces = 0
        tris = 0

        def acc_mesh(m: MeshData) -> None:
            nonlocal prims, meshes, verts, faces, tris
            prims += 1
            meshes += 1
            verts += m.vertex_count
            faces += m.face_count
            tris += m.triangle_count

        def acc_node(n: PrimNode) -> None:
            nonlocal prims
            prims += 1
            for m in n.meshes:
                acc_mesh(m)
            for c in n.children:
                acc_node(c)

        for m in self.base_meshes:
            acc_mesh(m)
        for c in self.base_children:
            acc_node(c)

        if self.variant_set_name is not None:
            vname = selected or self.default_variant
            assert vname is not None and vname in self.variants, f"unknown variant {vname}"
            vspec = self.variants[vname]
            for m in vspec.meshes:
                acc_mesh(m)
            for c in vspec.children:
                acc_node(c)

        return (prims, meshes, verts, faces, tris, len(looks_mats))

    def render_usda(self) -> str:
        lines: List[str] = [
            "#usda 1.0",
            "(",
            f'    defaultPrim = "{self.root_name}"',
            '    upAxis = "Y"',
            "    metersPerUnit = 1",
            ")",
            "",
        ]
        meta_lines: List[str] = []
        if self.root_material is not None:
            meta_lines.append('    prepend apiSchemas = ["MaterialBindingAPI"]')
        if self.variant_set_name is not None:
            meta_lines.append(f'    prepend variantSets = "{self.variant_set_name}"')
            meta_lines.append("    variants = {")
            meta_lines.append(f'        string {self.variant_set_name} = "{self.default_variant}"')
            meta_lines.append("    }")

        if meta_lines:
            lines.append(f'def Xform "{self.root_name}" (')
            lines.extend(meta_lines)
            lines.append(")")
        else:
            lines.append(f'def Xform "{self.root_name}"')
        lines.append("{")
        if self.root_material is not None:
            lines.append(f"    rel material:binding = </{self.root_name}/Looks/{self.root_material}>")

        looks_mats = self.used_materials()
        if looks_mats:
            lines.append('    def Scope "Looks"')
            lines.append("    {")
            for mat_name in looks_mats:
                lines.append(f'        def Material "{mat_name}" (')
                lines.append(
                    f"            prepend references = @../layers/material_defs.usda@</Materials/{mat_name}>"
                )
                lines.append("        )")
                lines.append("        {")
                lines.append("        }")
            lines.append("    }")

        for m in self.base_meshes:
            lines.extend(_format_mesh(m, "    ", self.root_name))
        for c in self.base_children:
            lines.extend(_format_prim_node(c, "    ", self.root_name))

        if self.variant_set_name is not None:
            lines.append(f'    variantSet "{self.variant_set_name}" = {{')
            for vname, vspec in self.variants.items():
                lines.append(f'        "{vname}" {{')
                for m in vspec.meshes:
                    lines.extend(_format_mesh(m, "            ", self.root_name))
                for c in vspec.children:
                    lines.extend(_format_prim_node(c, "            ", self.root_name))
                for target_name, mat_name in vspec.material_overrides.items():
                    lines.append(f'            over "{target_name}" (')
                    lines.append('                prepend apiSchemas = ["MaterialBindingAPI"]')
                    lines.append("            ) {")
                    lines.append(
                        f"                rel material:binding = </{self.root_name}/Looks/{mat_name}>"
                    )
                    lines.append("            }")
                lines.append("        }")
            lines.append("    }")

        lines.append("}")
        lines.append("")
        return "\n".join(lines)


def build_asset_catalog() -> Dict[str, AssetSpec]:
    catalog: Dict[str, AssetSpec] = {}

    # 1. FloorTile (3 meshes, variantSet tileFinish: Concrete / Slate)
    catalog["floor_tile"] = AssetSpec(
        filename="floor_tile.usda",
        root_name="FloorTile",
        base_meshes=[
            make_grid_box("Slab", 1.96, 0.08, 1.96, nx=3, ny=1, nz=3, cy=-0.04, material=None),
            make_grid_box("GroutTrim", 2.00, 0.04, 2.00, nx=2, ny=1, nz=2, cy=-0.06, material="SlateStone"),
            make_prism("AnchorPin", 0.04, 0.035, 0.03, sides=6, rings=1, cy=0.015, material="CastIron", translate=(0.82, 0.0, 0.82)),
        ],
        variant_set_name="tileFinish",
        default_variant="Concrete",
        variants={
            "Concrete": AssetVariantSpec(material_overrides={"Slab": "ConcreteFloor"}),
            "Slate": AssetVariantSpec(material_overrides={"Slab": "SlateStone"}),
        },
    )

    # 2. WallModule (variantSet wallStyle: Solid=4 meshes, Windowed=6 meshes)
    catalog["wall_module"] = AssetSpec(
        filename="wall_module.usda",
        root_name="WallModule",
        base_meshes=[
            make_grid_box("Baseboard", 2.0, 0.22, 0.22, nx=3, ny=1, nz=1, cy=0.11, material="OiledOak"),
            make_grid_box("CrownBeam", 2.0, 0.20, 0.24, nx=3, ny=1, nz=1, cy=3.70, material="CastIron"),
        ],
        variant_set_name="wallStyle",
        default_variant="Solid",
        variants={
            "Solid": AssetVariantSpec(
                meshes=[
                    make_grid_box("LowerWall", 2.0, 1.48, 0.18, nx=3, ny=2, nz=1, cy=0.96, material="SlateStone"),
                    make_grid_box("UpperWall", 2.0, 1.90, 0.16, nx=3, ny=2, nz=1, cy=2.65, material="ConcreteFloor"),
                ]
            ),
            "Windowed": AssetVariantSpec(
                meshes=[
                    make_grid_box("WallSill", 2.0, 0.90, 0.20, nx=3, ny=2, nz=1, cy=0.67, material="SlateStone"),
                    make_grid_box("LeftJamb", 0.28, 2.48, 0.20, nx=1, ny=3, nz=1, cx=-0.86, cy=2.36, material="CastIron"),
                    make_grid_box("RightJamb", 0.28, 2.48, 0.20, nx=1, ny=3, nz=1, cx=0.86, cy=2.36, material="CastIron"),
                    make_grid_box("GlassPane", 1.44, 2.44, 0.03, nx=2, ny=3, nz=1, cy=2.36, material="FrostedGlass"),
                ]
            ),
        },
    )

    # 3. RoofTruss (6 meshes including pentagonal gusset plate)
    gusset_profile = [(-0.28, 0.0), (0.28, 0.0), (0.22, 0.22), (0.0, 0.34), (-0.22, 0.22)]
    catalog["roof_truss"] = AssetSpec(
        filename="roof_truss.usda",
        root_name="RoofTruss",
        base_meshes=[
            make_grid_box("BottomChord", 11.6, 0.16, 0.16, nx=6, ny=1, nz=1, cy=0.0, material="CastIron"),
            make_grid_box("TopChordLeft", 6.1, 0.14, 0.14, nx=4, ny=1, nz=1, material="CastIron", translate=(-2.9, 0.65, 0.0), rotate_xyz=(0.0, 0.0, 12.0)),
            make_grid_box("TopChordRight", 6.1, 0.14, 0.14, nx=4, ny=1, nz=1, material="CastIron", translate=(2.9, 0.65, 0.0), rotate_xyz=(0.0, 0.0, -12.0)),
            make_grid_box("KingPost", 0.14, 1.25, 0.14, nx=1, ny=3, nz=1, cy=0.625, material="BrushedSteel"),
            make_extruded_polygon("CenterGusset", gusset_profile, depth=0.18, material="BrassAccent", translate=(0.0, 0.05, 0.0)),
            make_prism("TieBolt", 0.045, 0.045, 0.24, sides=8, rings=1, material="BrassAccent", translate=(0.0, 0.18, 0.0), rotate_xyz=(90.0, 0.0, 0.0)),
        ],
    )

    # 4. Workbench (variantSet benchTier: Standard=9 meshes, HeavyDuty=11 meshes)
    catalog["workbench"] = AssetSpec(
        filename="workbench.usda",
        root_name="Workbench",
        base_meshes=[
            make_grid_box("TopSlab", 1.80, 0.09, 0.84, nx=4, ny=1, nz=2, cy=0.86, material="OiledOak"),
            make_grid_box("ApronFront", 1.62, 0.12, 0.05, nx=3, ny=1, nz=1, cy=0.76, cz=0.35, material="PaintedNavy"),
            make_grid_box("ApronBack", 1.62, 0.12, 0.05, nx=3, ny=1, nz=1, cy=0.76, cz=-0.35, material="PaintedNavy"),
            make_grid_box("LegFL", 0.09, 0.82, 0.09, nx=1, ny=3, nz=1, cx=-0.78, cy=0.41, cz=0.33, material="CastIron"),
            make_grid_box("LegFR", 0.09, 0.82, 0.09, nx=1, ny=3, nz=1, cx=0.78, cy=0.41, cz=0.33, material="CastIron"),
            make_grid_box("LegBL", 0.09, 0.82, 0.09, nx=1, ny=3, nz=1, cx=-0.78, cy=0.41, cz=-0.33, material="CastIron"),
            make_grid_box("LegBR", 0.09, 0.82, 0.09, nx=1, ny=3, nz=1, cx=0.78, cy=0.41, cz=-0.33, material="CastIron"),
            make_grid_box("LowerDeck", 1.60, 0.05, 0.68, nx=3, ny=1, nz=2, cy=0.22, material="OiledOak"),
            make_prism("BenchVise", 0.09, 0.075, 0.18, sides=8, rings=2, material="CastIron", translate=(-0.72, 0.96, 0.36), rotate_xyz=(0.0, 0.0, 90.0)),
        ],
        variant_set_name="benchTier",
        default_variant="Standard",
        variants={
            "Standard": AssetVariantSpec(),
            "HeavyDuty": AssetVariantSpec(
                meshes=[
                    make_grid_box("SteelOverlay", 1.76, 0.02, 0.80, nx=3, ny=1, nz=2, cy=0.915, material="BrushedSteel"),
                    make_grid_box("BackRiser", 1.76, 0.56, 0.04, nx=4, ny=2, nz=1, cy=1.20, cz=-0.39, material="PaintedNavy"),
                ]
            ),
        },
    )

    # 5. DraftingTable (nested Xform groups, 8 meshes)
    catalog["drafting_table"] = AssetSpec(
        filename="drafting_table.usda",
        root_name="DraftingTable",
        base_children=[
            PrimNode(
                name="BaseFrame",
                meshes=[
                    make_grid_box("LeftStand", 0.07, 0.84, 0.68, nx=1, ny=3, nz=2, cx=-0.62, cy=0.42, material="CastIron"),
                    make_grid_box("RightStand", 0.07, 0.84, 0.68, nx=1, ny=3, nz=2, cx=0.62, cy=0.42, material="CastIron"),
                    make_prism("FootBar", 0.03, 0.03, 1.28, sides=8, rings=2, material="BrushedSteel", translate=(0.0, 0.20, 0.10), rotate_xyz=(0.0, 0.0, 90.0)),
                ],
            ),
            PrimNode(
                name="TiltedBoard",
                translate=(0.0, 0.92, 0.0),
                rotate_xyz=(18.0, 0.0, 0.0),
                meshes=[
                    make_grid_box("BoardDeck", 1.48, 0.05, 0.94, nx=4, ny=1, nz=3, material="OiledOak"),
                    make_grid_box("PencilLedge", 1.46, 0.04, 0.04, nx=3, ny=1, nz=1, cy=0.04, cz=0.45, material="BrassAccent"),
                    make_grid_box("ParallelRule", 1.44, 0.015, 0.07, nx=3, ny=1, nz=1, cy=0.035, cz=0.08, material="BrushedSteel"),
                    make_prism("PivotKnobL", 0.045, 0.045, 0.06, sides=10, rings=1, material="BrassAccent", translate=(-0.68, -0.05, 0.0), rotate_xyz=(0.0, 0.0, 90.0)),
                    make_prism("PivotKnobR", 0.045, 0.045, 0.06, sides=10, rings=1, material="BrassAccent", translate=(0.68, -0.05, 0.0), rotate_xyz=(0.0, 0.0, 90.0)),
                ],
            ),
        ],
    )

    # 6. StorageRack (variantSet rackLoad: Empty=8 meshes, Loaded=14 meshes)
    catalog["storage_rack"] = AssetSpec(
        filename="storage_rack.usda",
        root_name="StorageRack",
        base_meshes=[
            make_grid_box("PostFL", 0.06, 2.10, 0.06, nx=1, ny=4, nz=1, cx=-0.68, cy=1.05, cz=0.28, material="CastIron"),
            make_grid_box("PostFR", 0.06, 2.10, 0.06, nx=1, ny=4, nz=1, cx=0.68, cy=1.05, cz=0.28, material="CastIron"),
            make_grid_box("PostBL", 0.06, 2.10, 0.06, nx=1, ny=4, nz=1, cx=-0.68, cy=1.05, cz=-0.28, material="CastIron"),
            make_grid_box("PostBR", 0.06, 2.10, 0.06, nx=1, ny=4, nz=1, cx=0.68, cy=1.05, cz=-0.28, material="CastIron"),
            make_grid_box("Shelf0", 1.38, 0.04, 0.56, nx=3, ny=1, nz=2, cy=0.18, material="BrushedSteel"),
            make_grid_box("Shelf1", 1.38, 0.04, 0.56, nx=3, ny=1, nz=2, cy=0.78, material="BrushedSteel"),
            make_grid_box("Shelf2", 1.38, 0.04, 0.56, nx=3, ny=1, nz=2, cy=1.38, material="BrushedSteel"),
            make_grid_box("Shelf3", 1.38, 0.04, 0.56, nx=3, ny=1, nz=2, cy=1.98, material="BrushedSteel"),
        ],
        variant_set_name="rackLoad",
        default_variant="Loaded",
        variants={
            "Empty": AssetVariantSpec(),
            "Loaded": AssetVariantSpec(
                meshes=[
                    make_grid_box("CrateA0", 0.42, 0.30, 0.42, nx=2, ny=2, nz=2, material="OiledOak", translate=(-0.38, 0.35, 0.0)),
                    make_grid_box("CrateA1", 0.42, 0.30, 0.42, nx=2, ny=2, nz=2, material="PaintedNavy", translate=(0.28, 0.35, 0.02), rotate_xyz=(0.0, 7.5, 0.0)),
                    make_grid_box("CrateB0", 0.38, 0.28, 0.38, nx=2, ny=2, nz=2, material="PaintedNavy", translate=(-0.36, 0.94, 0.0)),
                    make_prism("CanisterB1", 0.14, 0.14, 0.34, sides=12, rings=2, material="BrassAccent", translate=(0.30, 0.97, 0.0)),
                    make_grid_box("CrateC0", 0.44, 0.26, 0.40, nx=2, ny=2, nz=2, material="OiledOak", translate=(-0.32, 1.53, 0.0)),
                    make_prism("CanisterC1", 0.13, 0.11, 0.30, sides=10, rings=2, material="BrushedSteel", translate=(0.32, 1.55, -0.02)),
                ]
            ),
        },
    )

    # 7. WorkshopStool (7 meshes: 12-gon seat, torus footring, octagonal spindle, 4 splayed legs)
    stool_legs: List[MeshData] = []
    for k in range(4):
        ang_deg = 45.0 + 90.0 * k
        rad = math.radians(ang_deg)
        stool_legs.append(
            make_prism(
                f"Leg{k}",
                0.024,
                0.028,
                0.62,
                sides=8,
                rings=2,
                material="CastIron",
                translate=(0.14 * math.cos(rad), 0.30, 0.14 * math.sin(rad)),
                rotate_xyz=(0.0, -ang_deg, 10.0),
            )
        )
    catalog["workshop_stool"] = AssetSpec(
        filename="workshop_stool.usda",
        root_name="WorkshopStool",
        base_meshes=[
            make_prism("SeatDisk", 0.19, 0.18, 0.055, sides=12, rings=2, cy=0.64, material="OiledOak"),
            make_prism("Spindle", 0.032, 0.032, 0.24, sides=8, rings=2, cy=0.50, material="BrushedSteel"),
            make_torus("FootRing", 0.17, 0.014, major_segs=14, minor_segs=6, cy=0.22, material="BrassAccent"),
            *stool_legs,
        ],
    )

    # 8. ToolCabinet (10 meshes)
    drawers = [
        make_grid_box(
            f"Drawer{i}",
            0.78,
            0.12,
            0.04,
            nx=2,
            ny=1,
            nz=1,
            cy=0.20 + i * 0.135,
            cz=0.29,
            material="BrushedSteel" if i % 2 == 0 else "BrassAccent",
        )
        for i in range(6)
    ]
    catalog["tool_cabinet"] = AssetSpec(
        filename="tool_cabinet.usda",
        root_name="ToolCabinet",
        base_meshes=[
            make_grid_box("CabinetBody", 0.86, 0.92, 0.56, nx=3, ny=3, nz=2, cy=0.54, material="PaintedNavy"),
            make_grid_box("TopMat", 0.84, 0.02, 0.54, nx=2, ny=1, nz=2, cy=1.01, material="SlateStone"),
            *drawers,
            make_prism("WheelL", 0.045, 0.045, 0.04, sides=10, rings=1, material="CastIron", translate=(-0.34, 0.045, 0.0), rotate_xyz=(0.0, 0.0, 90.0)),
            make_prism("WheelR", 0.045, 0.045, 0.04, sides=10, rings=1, material="CastIron", translate=(0.34, 0.045, 0.0), rotate_xyz=(0.0, 0.0, 90.0)),
        ],
    )

    # 9. PendantLamp (5 meshes, 16-sided revolved shade & diffuser)
    catalog["pendant_lamp"] = AssetSpec(
        filename="pendant_lamp.usda",
        root_name="PendantLamp",
        base_meshes=[
            make_prism("Canopy", 0.11, 0.08, 0.05, sides=10, rings=1, cy=-0.025, material="CastIron"),
            make_prism("DropRod", 0.014, 0.014, 0.85, sides=6, rings=2, cy=-0.47, material="BrassAccent"),
            make_prism("Shade", 0.28, 0.09, 0.24, sides=16, rings=3, cap_bottom=False, cap_top=True, cy=-1.00, material="PaintedNavy", double_sided=True),
            make_prism("Socket", 0.045, 0.04, 0.09, sides=8, rings=1, cy=-0.92, material="BrassAccent"),
            make_prism("Diffuser", 0.24, 0.22, 0.02, sides=16, rings=1, cy=-1.10, material="FrostedGlass"),
        ],
    )

    # 10. AnvilBlock (6 meshes)
    horn_profile = [(-0.28, 0.0), (0.20, 0.0), (0.36, 0.10), (0.20, 0.16), (-0.28, 0.16)]
    catalog["anvil_block"] = AssetSpec(
        filename="anvil_block.usda",
        root_name="AnvilBlock",
        base_meshes=[
            make_prism("TimberStump", 0.28, 0.26, 0.62, sides=10, rings=3, cy=0.31, material="OiledOak"),
            make_torus("IronBandLow", 0.275, 0.016, major_segs=14, minor_segs=6, cy=0.14, material="CastIron"),
            make_torus("IronBandHigh", 0.265, 0.016, major_segs=14, minor_segs=6, cy=0.52, material="CastIron"),
            make_grid_box("AnvilFoot", 0.42, 0.08, 0.24, nx=2, ny=1, nz=2, cy=0.66, material="CastIron"),
            make_grid_box("AnvilWaist", 0.28, 0.14, 0.16, nx=2, ny=2, nz=1, cy=0.77, material="CastIron"),
            make_extruded_polygon("AnvilHornTop", horn_profile, depth=0.18, material="BrushedSteel", translate=(0.0, 0.84, 0.0)),
        ],
    )

    # 11. PartsTray (variantSet trayContents: Fasteners=8 meshes, Gears=6 meshes)
    catalog["parts_tray"] = AssetSpec(
        filename="parts_tray.usda",
        root_name="PartsTray",
        base_meshes=[
            make_grid_box("TrayShell", 0.44, 0.08, 0.30, nx=3, ny=1, nz=2, cy=0.04, material="PaintedNavy"),
            make_grid_box("DividerA", 0.02, 0.07, 0.26, nx=1, ny=1, nz=2, cx=-0.07, cy=0.045, material="BrushedSteel"),
            make_grid_box("DividerB", 0.02, 0.07, 0.26, nx=1, ny=1, nz=2, cx=0.07, cy=0.045, material="BrushedSteel"),
        ],
        variant_set_name="trayContents",
        default_variant="Fasteners",
        variants={
            "Fasteners": AssetVariantSpec(
                meshes=[
                    make_prism("HexNut0", 0.028, 0.028, 0.02, sides=6, rings=1, material="BrassAccent", translate=(-0.15, 0.09, -0.05)),
                    make_prism("HexNut1", 0.028, 0.028, 0.02, sides=6, rings=1, material="BrassAccent", translate=(-0.14, 0.09, 0.05)),
                    make_prism("HexNut2", 0.024, 0.024, 0.02, sides=6, rings=1, material="BrushedSteel", translate=(0.0, 0.09, -0.04)),
                    make_prism("Bolt0", 0.014, 0.014, 0.09, sides=8, rings=2, material="BrushedSteel", translate=(0.14, 0.095, -0.03), rotate_xyz=(0.0, 20.0, 90.0)),
                    make_prism("Bolt1", 0.014, 0.014, 0.09, sides=8, rings=2, material="CastIron", translate=(0.15, 0.095, 0.05), rotate_xyz=(0.0, -15.0, 90.0)),
                ]
            ),
            "Gears": AssetVariantSpec(
                meshes=[
                    make_torus("GearRing0", 0.055, 0.016, major_segs=12, minor_segs=6, material="BrassAccent", translate=(-0.14, 0.095, 0.0)),
                    make_torus("GearRing1", 0.048, 0.014, major_segs=10, minor_segs=6, material="BrushedSteel", translate=(0.0, 0.095, 0.02)),
                    make_prism("SpindlePin", 0.022, 0.018, 0.12, sides=10, rings=2, material="CastIron", translate=(0.14, 0.10, 0.0), rotate_xyz=(90.0, 0.0, 0.0)),
                ]
            ),
        },
    )

    # 12. DisplayPlinth (5 meshes including pure-triangle geodesic polyhedron; Pedestal inherits root material)
    catalog["display_plinth"] = AssetSpec(
        filename="display_plinth.usda",
        root_name="DisplayPlinth",
        root_material="SlateStone",
        base_meshes=[
            make_grid_box("Pedestal", 0.56, 0.96, 0.56, nx=2, ny=3, nz=2, cy=0.48, material=None),
            make_grid_box("BrassTrim", 0.60, 0.04, 0.60, nx=2, ny=1, nz=2, cy=0.98, material="BrassAccent"),
            make_grid_box("Plaque", 0.22, 0.08, 0.015, nx=2, ny=1, nz=1, cy=0.80, cz=0.29, material="BrassAccent"),
            make_grid_box("GlassHood", 0.50, 0.54, 0.50, nx=2, ny=2, nz=2, cy=1.27, material="FrostedGlass"),
            make_geodesic_octahedron("ArtifactPoly", radius=0.16, subdivisions=2, cy=1.24, material="BrushedSteel"),
        ],
    )

    return catalog


# ---------------------------------------------------------------------------
# Stage layout and sublayer generation
# ---------------------------------------------------------------------------


@dataclass
class Placement:
    group: str
    prim_name: str
    asset_key: str
    translate: Optional[Vec3] = None
    rotate_xyz: Optional[Vec3] = None
    scale: Optional[Vec3] = None
    matrix: Optional[Tuple[Tuple[float, ...], ...]] = None
    variant: Optional[str] = None


def build_placements() -> Tuple[List[Placement], List[Placement]]:
    """Returns (architecture_placements, furnishing_placements)."""
    arch: List[Placement] = []
    furn: List[Placement] = []

    # --- Architecture ---
    # 8 x 6 = 48 FloorTiles (alternating Concrete / Slate)
    idx = 0
    for gx in range(8):
        for gz in range(6):
            idx += 1
            x = -7.0 + gx * 2.0
            z = -5.0 + gz * 2.0
            variant = "Slate" if (gx + gz) % 2 == 0 else "Concrete"
            arch.append(
                Placement(
                    group="FloorGrid",
                    prim_name=f"Tile_{idx:02d}",
                    asset_key="floor_tile",
                    translate=(x, 0.0, z),
                    variant=variant,
                )
            )

    # Perimeter WallModules: 8 North + 8 South + 6 East + 6 West = 28 walls
    widx = 0
    for gx in range(8):
        widx += 1
        x = -7.0 + gx * 2.0
        arch.append(
            Placement(
                group="WallsNorth",
                prim_name=f"Wall_{widx:02d}",
                asset_key="wall_module",
                translate=(x, 0.0, -6.0),
                variant="Windowed" if gx % 2 == 1 else "Solid",
            )
        )
    for gx in range(8):
        widx += 1
        x = -7.0 + gx * 2.0
        arch.append(
            Placement(
                group="WallsSouth",
                prim_name=f"Wall_{widx:02d}",
                asset_key="wall_module",
                translate=(x, 0.0, 6.0),
                rotate_xyz=(0.0, 180.0, 0.0),
                variant="Windowed" if gx in (1, 3, 4, 6) else "Solid",
            )
        )
    for gz in range(6):
        widx += 1
        z = -5.0 + gz * 2.0
        arch.append(
            Placement(
                group="WallsWest",
                prim_name=f"Wall_{widx:02d}",
                asset_key="wall_module",
                translate=(-8.0, 0.0, z),
                rotate_xyz=(0.0, 90.0, 0.0),
                variant="Windowed" if gz in (1, 4) else "Solid",
            )
        )
    for gz in range(6):
        widx += 1
        z = -5.0 + gz * 2.0
        arch.append(
            Placement(
                group="WallsEast",
                prim_name=f"Wall_{widx:02d}",
                asset_key="wall_module",
                translate=(8.0, 0.0, z),
                rotate_xyz=(0.0, -90.0, 0.0),
                variant="Windowed" if gz in (1, 4) else "Solid",
            )
        )

    # 10 RoofTrusses spanning Z
    for t in range(10):
        z = -4.5 + t * 1.0
        arch.append(
            Placement(
                group="RoofStructure",
                prim_name=f"Truss_{t + 1:02d}",
                asset_key="roof_truss",
                translate=(0.0, 3.80, z),
                scale=(1.35, 1.0, 1.0),
            )
        )

    # --- Furnishings across 6 workshop bays ---
    # 36 Workbenches (6 bays x 6)
    wb_idx = 0
    for bay in range(6):
        bx = -6.0 + (bay % 3) * 6.0
        bz = -3.2 if bay < 3 else 2.8
        for k in range(6):
            wb_idx += 1
            lx = -1.8 + (k % 3) * 1.8
            lz = -1.0 if k < 3 else 1.0
            yaw = 0.0 if k < 3 else 180.0
            furn.append(
                Placement(
                    group=f"Bay_{bay + 1:02d}",
                    prim_name=f"Workbench_{wb_idx:02d}",
                    asset_key="workbench",
                    translate=(bx + lx, 0.0, bz + lz),
                    rotate_xyz=(0.0, yaw, 0.0),
                    variant="HeavyDuty" if wb_idx % 2 == 0 else "Standard",
                )
            )

    # 24 DraftingTables (4 rows x 6)
    dt_idx = 0
    for r in range(4):
        for c in range(6):
            dt_idx += 1
            x = -6.5 + c * 2.6
            z = -4.6 + r * 3.05
            # Use a matrix4d xformOp on every 4th drafting table to exercise matrix4d composition
            if dt_idx % 4 == 0:
                ang = math.radians(15.0 * (r - 1))
                ca, sa = math.cos(ang), math.sin(ang)
                mat = (
                    (ca, 0.0, -sa, 0.0),
                    (0.0, 1.0, 0.0, 0.0),
                    (sa, 0.0, ca, 0.0),
                    (x, 0.0, z, 1.0),
                )
                furn.append(
                    Placement(
                        group="DraftingStudio",
                        prim_name=f"DraftingTable_{dt_idx:02d}",
                        asset_key="drafting_table",
                        matrix=mat,
                    )
                )
            else:
                furn.append(
                    Placement(
                        group="DraftingStudio",
                        prim_name=f"DraftingTable_{dt_idx:02d}",
                        asset_key="drafting_table",
                        translate=(x, 0.0, z),
                        rotate_xyz=(0.0, 90.0 if (r + c) % 2 == 0 else -90.0, 0.0),
                    )
                )

    # 32 StorageRacks (24 Loaded, 8 Empty)
    sr_idx = 0
    for aisle in range(4):
        for slot in range(8):
            sr_idx += 1
            x = -7.0 + slot * 2.0
            z = -5.2 + aisle * 3.45
            furn.append(
                Placement(
                    group="StorageAisles",
                    prim_name=f"StorageRack_{sr_idx:02d}",
                    asset_key="storage_rack",
                    translate=(x, 0.0, z),
                    rotate_xyz=(0.0, 0.0 if aisle % 2 == 0 else 180.0, 0.0),
                    variant="Empty" if sr_idx % 4 == 0 else "Loaded",
                )
            )

    # 40 WorkshopStools
    for s in range(40):
        row = s // 10
        col = s % 10
        x = -6.75 + col * 1.5
        z = -4.2 + row * 2.8
        furn.append(
            Placement(
                group="Seating",
                prim_name=f"Stool_{s + 1:02d}",
                asset_key="workshop_stool",
                translate=(x, 0.0, z),
                rotate_xyz=(0.0, (s * 27) % 360, 0.0),
            )
        )

    # 18 ToolCabinets
    for tc in range(18):
        side = -1.0 if tc < 9 else 1.0
        slot = tc % 9
        furn.append(
            Placement(
                group="ToolWall",
                prim_name=f"ToolCabinet_{tc + 1:02d}",
                asset_key="tool_cabinet",
                translate=(-6.4 + slot * 1.6, 0.0, side * 5.4),
                rotate_xyz=(0.0, 0.0 if side < 0 else 180.0, 0.0),
            )
        )

    # 24 PendantLamps (6 x 4 overhead grid)
    lp_idx = 0
    for gx in range(6):
        for gz in range(4):
            lp_idx += 1
            furn.append(
                Placement(
                    group="OverheadLighting",
                    prim_name=f"PendantLamp_{lp_idx:02d}",
                    asset_key="pendant_lamp",
                    translate=(-6.25 + gx * 2.5, 3.75, -3.75 + gz * 2.5),
                )
            )

    # 12 AnvilBlocks
    for a in range(12):
        furn.append(
            Placement(
                group="SmithyRow",
                prim_name=f"AnvilBlock_{a + 1:02d}",
                asset_key="anvil_block",
                translate=(-5.5 + a * 1.0, 0.0, 0.0),
                rotate_xyz=(0.0, 15.0 * (a % 4), 0.0),
            )
        )

    # 24 PartsTrays (14 Fasteners, 10 Gears)
    for pt in range(24):
        furn.append(
            Placement(
                group="PartsBench",
                prim_name=f"PartsTray_{pt + 1:02d}",
                asset_key="parts_tray",
                translate=(-5.75 + (pt % 12) * 1.05, 0.905, -2.2 if pt < 12 else 2.2),
                rotate_xyz=(0.0, (pt * 15) % 90, 0.0),
                variant="Fasteners" if pt < 14 else "Gears",
            )
        )

    # 12 DisplayPlinths
    for dp in range(12):
        furn.append(
            Placement(
                group="ShowcaseGallery",
                prim_name=f"DisplayPlinth_{dp + 1:02d}",
                asset_key="display_plinth",
                translate=(-6.6 + dp * 1.2, 0.0, -4.8 if dp % 2 == 0 else 4.8),
                scale=(1.0, 1.0 + 0.05 * (dp % 3), 1.0),
            )
        )

    return arch, furn


# Cross-layer overrides applied by layers/overrides.usda.
# Every override targets an instance root prim directly (never a child under an instanceable prim),
# so atelier_stage.usda and atelier_stage_instanced.usda compose to the exact same scene.
VARIANT_OVERRIDES: Dict[str, Tuple[str, str]] = {
    "/Atelier/Furnishings/Bay_01/Workbench_01": ("benchTier", "HeavyDuty"),
    "/Atelier/Furnishings/StorageAisles/StorageRack_04": ("rackLoad", "Loaded"),
    "/Atelier/Architecture/WallsNorth/Wall_01": ("wallStyle", "Windowed"),
    "/Atelier/Furnishings/PartsBench/PartsTray_15": ("trayContents", "Fasteners"),
}


def render_material_defs_layer() -> str:
    materials = [
        ("BrushedSteel", (0.76, 0.78, 0.81), 0.90, 0.24, 1.0, (0.0, 0.0, 0.0)),
        ("CastIron", (0.22, 0.23, 0.25), 0.85, 0.56, 1.0, (0.0, 0.0, 0.0)),
        ("OiledOak", (0.52, 0.34, 0.19), 0.00, 0.48, 1.0, (0.0, 0.0, 0.0)),
        ("SlateStone", (0.28, 0.31, 0.35), 0.00, 0.66, 1.0, (0.0, 0.0, 0.0)),
        ("ConcreteFloor", (0.56, 0.55, 0.52), 0.00, 0.82, 1.0, (0.0, 0.0, 0.0)),
        ("PaintedNavy", (0.14, 0.23, 0.38), 0.10, 0.36, 1.0, (0.0, 0.0, 0.0)),
        ("BrassAccent", (0.82, 0.66, 0.28), 0.95, 0.22, 1.0, (0.0, 0.0, 0.0)),
        ("FrostedGlass", (0.86, 0.92, 0.96), 0.00, 0.12, 0.45, (0.02, 0.03, 0.04)),
    ]
    lines = [
        "#usda 1.0",
        "(",
        '    defaultPrim = "Materials"',
        '    upAxis = "Y"',
        "    metersPerUnit = 1",
        ")",
        "",
        'def Scope "Materials"',
        "{",
    ]
    for name, diff, metal, rough, opacity, emissive in materials:
        lines.extend(
            [
                f'    def Material "{name}"',
                "    {",
                f"        token outputs:surface.connect = </Materials/{name}/PreviewSurface.outputs:surface>",
                "",
                '        def Shader "PreviewSurface"',
                "        {",
                '            uniform token info:id = "UsdPreviewSurface"',
                f"            color3f inputs:diffuseColor = ({_fmt_f(diff[0])}, {_fmt_f(diff[1])}, {_fmt_f(diff[2])})",
                f"            color3f inputs:emissiveColor = ({_fmt_f(emissive[0])}, {_fmt_f(emissive[1])}, {_fmt_f(emissive[2])})",
                f"            float inputs:metallic = {_fmt_f(metal)}",
                f"            float inputs:opacity = {_fmt_f(opacity)}",
                f"            float inputs:roughness = {_fmt_f(rough)}",
                "            token outputs:surface",
                "        }",
                "    }",
            ]
        )
    lines.extend(["}", ""])
    return "\n".join(lines)


def render_materials_layer() -> str:
    return """#usda 1.0
(
    defaultPrim = "Atelier"
    upAxis = "Y"
    metersPerUnit = 1
)

def Xform "Atelier"
{
    def Scope "Materials" (
        prepend references = @./material_defs.usda@</Materials>
    )
    {
    }
}
"""


def render_placement_layer(
    section_name: str,
    placements: Sequence[Placement],
    catalog: Dict[str, AssetSpec],
    instanceable: bool,
) -> str:
    groups: Dict[str, List[Placement]] = {}
    for p in placements:
        groups.setdefault(p.group, []).append(p)

    lines = [
        "#usda 1.0",
        "(",
        '    defaultPrim = "Atelier"',
        '    upAxis = "Y"',
        "    metersPerUnit = 1",
        ")",
        "",
        'def Xform "Atelier"',
        "{",
        f'    def Xform "{section_name}"',
        "    {",
    ]
    for gname, items in groups.items():
        lines.append(f'        def Xform "{gname}"')
        lines.append("        {")
        for p in items:
            asset = catalog[p.asset_key]
            lines.append(f'            def Xform "{p.prim_name}" (')
            if instanceable:
                lines.append("                instanceable = true")
            lines.append(
                f"                prepend references = @../assets/{asset.filename}@</{asset.root_name}>"
            )
            if p.variant is not None and asset.variant_set_name is not None:
                lines.append("                variants = {")
                lines.append(f'                    string {asset.variant_set_name} = "{p.variant}"')
                lines.append("                }")
            lines.append("            )")
            lines.append("            {")
            lines.extend(
                _format_xform_ops("                ", p.translate, p.rotate_xyz, p.scale, p.matrix)
            )
            lines.append("            }")
        lines.append("        }")
    lines.extend(["    }", "}", ""])
    return "\n".join(lines)


def render_overrides_layer() -> str:
    return """#usda 1.0
(
    defaultPrim = "Atelier"
    upAxis = "Y"
    metersPerUnit = 1
)

over "Atelier"
{
    over "Architecture"
    {
        over "WallsNorth"
        {
            over "Wall_01" (
                variants = {
                    string wallStyle = "Windowed"
                }
            )
            {
            }
        }
    }

    over "Furnishings"
    {
        over "Bay_01"
        {
            over "Workbench_01" (
                variants = {
                    string benchTier = "HeavyDuty"
                }
            )
            {
                double3 xformOp:translate = (-7.65, 0, -4.15)
                float3 xformOp:rotateXYZ = (0, 5, 0)
                uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            }
        }

        over "StorageAisles"
        {
            over "StorageRack_04" (
                variants = {
                    string rackLoad = "Loaded"
                }
            )
            {
            }
        }

        over "PartsBench"
        {
            over "PartsTray_15" (
                variants = {
                    string trayContents = "Fasteners"
                }
            )
            {
            }
        }

        over "Seating"
        {
            over "Stool_01"
            {
                double3 xformOp:translate = (-6.5, 0, -3.95)
                float3 xformOp:rotateXYZ = (0, 42, 0)
                uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateXYZ"]
            }
        }

        over "ShowcaseGallery"
        {
            over "DisplayPlinth_01" (
                prepend apiSchemas = ["MaterialBindingAPI"]
            )
            {
                rel material:binding = </Atelier/Materials/OiledOak>
                float3 xformOp:scale = (1.05, 1.12, 1.05)
                uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:scale"]
            }
        }
    }
}
"""


def render_root_stage(instanced: bool) -> str:
    furn = "./layers/furnishings_instanced.usda" if instanced else "./layers/furnishings.usda"
    arch = "./layers/architecture_instanced.usda" if instanced else "./layers/architecture.usda"
    return f"""#usda 1.0
(
    defaultPrim = "Atelier"
    upAxis = "Y"
    metersPerUnit = 1
    subLayers = [
        @./layers/overrides.usda@,
        @{furn}@,
        @{arch}@,
        @./layers/materials.usda@
    ]
)
"""


def render_missing_ref_stage() -> str:
    return """#usda 1.0
(
    defaultPrim = "Atelier"
    upAxis = "Y"
    metersPerUnit = 1
    subLayers = [
        @./atelier_stage.usda@
    ]
)

over "Atelier"
{
    def Xform "MissingReferenceProbe" (
        prepend references = @./assets/deliberately_missing_asset.usda@</MissingAsset>
    )
    {
        double3 xformOp:translate = (0, 0, 0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
}
"""


def compute_expected_counts(
    catalog: Dict[str, AssetSpec],
    arch: Sequence[Placement],
    furn: Sequence[Placement],
) -> Dict[str, int]:
    # Static non-asset prims:
    # /Atelier (1)
    # /Atelier/Materials (1) + 8 Material + 8 Shader = 17
    # /Atelier/Architecture (1) + unique arch groups
    # /Atelier/Furnishings (1) + unique furn groups
    arch_groups = {p.group for p in arch}
    furn_groups = {p.group for p in furn}
    static_prims = 1 + 1 + 16 + 1 + len(arch_groups) + 1 + len(furn_groups)

    total_prims = static_prims
    total_meshes = 0
    total_verts = 0
    total_faces = 0
    total_tris = 0
    total_materials = 8  # /Atelier/Materials/*
    instance_roots = 0

    for section, items in (("Architecture", arch), ("Furnishings", furn)):
        for p in items:
            instance_roots += 1
            full_path = f"/Atelier/{section}/{p.group}/{p.prim_name}"
            asset = catalog[p.asset_key]
            selected = p.variant
            if full_path in VARIANT_OVERRIDES:
                _, selected = VARIANT_OVERRIDES[full_path]
            prims, meshes, verts, faces, tris, mats = asset.count_for_variant(selected)
            total_prims += prims
            total_meshes += meshes
            total_verts += verts
            total_faces += faces
            total_tris += tris
            total_materials += mats

    no_proxy_prims = static_prims + instance_roots
    return {
        "prims": total_prims,
        "meshes": total_meshes,
        "vertices": total_verts,
        "faces": total_faces,
        "triangles": total_tris,
        "materials": total_materials,
        "instance_roots": instance_roots,
        "no_proxy_prims": no_proxy_prims,
        "missing_ref_prims": total_prims + 1,
    }


def generate_all_files() -> Tuple[Dict[str, str], Dict[str, int]]:
    catalog = build_asset_catalog()
    arch, furn = build_placements()
    counts = compute_expected_counts(catalog, arch, furn)

    files: Dict[str, str] = {}
    for asset in catalog.values():
        files[f"assets/{asset.filename}"] = asset.render_usda()

    files["layers/material_defs.usda"] = render_material_defs_layer()
    files["layers/materials.usda"] = render_materials_layer()
    files["layers/architecture.usda"] = render_placement_layer(
        "Architecture", arch, catalog, instanceable=False
    )
    files["layers/architecture_instanced.usda"] = render_placement_layer(
        "Architecture", arch, catalog, instanceable=True
    )
    files["layers/furnishings.usda"] = render_placement_layer(
        "Furnishings", furn, catalog, instanceable=False
    )
    files["layers/furnishings_instanced.usda"] = render_placement_layer(
        "Furnishings", furn, catalog, instanceable=True
    )
    files["layers/overrides.usda"] = render_overrides_layer()
    files["atelier_stage.usda"] = render_root_stage(instanced=False)
    files["atelier_stage_instanced.usda"] = render_root_stage(instanced=True)
    files["atelier_stage_missing_ref.usda"] = render_missing_ref_stage()
    return files, counts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check",
        action="store_true",
        help="Verify committed files match generator output without writing.",
    )
    args = parser.parse_args()

    out_dir = Path(__file__).resolve().parent
    files, counts = generate_all_files()

    if args.check:
        mismatches: List[str] = []
        for rel, expected in sorted(files.items()):
            path = out_dir / rel
            if not path.is_file():
                mismatches.append(f"MISSING {rel}")
                continue
            actual = path.read_text(encoding="utf-8")
            if actual != expected:
                mismatches.append(f"DIFF {rel}")
        if mismatches:
            for m in mismatches:
                print(m, file=sys.stderr)
            return 1
        print("OK: all generated files match deterministic output.")
    else:
        for rel, content in sorted(files.items()):
            path = out_dir / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, encoding="utf-8", newline="\n")

    digest = hashlib.sha256()
    total_bytes = 0
    for rel in sorted(files):
        data = files[rel].encode("utf-8")
        total_bytes += len(data)
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(data)

    print(
        f"Forge Atelier generated: {len(files)} files ({total_bytes:,} bytes), "
        f"sha256={digest.hexdigest()[:16]}"
    )
    for k, v in counts.items():
        print(f"  {k}: {v}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
