# Stage 5: mesh and 3D creation

The skin is the outer surface of a car, edited as a polygon mesh and saved as `bsm` text.
The solver does not read a mesh. `skin::compile` turns the mesh into the nodes, beams and
mass a `.bsn` body already has, and the existing solver steps that body.

## What is implemented

**Editing (m1).** `mesh::Editor` selects faces, moves them and extrudes them along their
outward normals. Undo and redo restore the mesh, the selection and the paint. A lattice
vertex follows a chassis node. `Editor::pose` parks every vertex on that node plus the
rest offset, which is how an extruded nose used to follow a crash without pushing back.

**Coupling.** `skin::compile` builds a `Body` from the current skin.

- A vertex that is a chassis node, in the same order the file listed the nodes, keeps
  that node's id, groups and (with `MassFrom::Inherit`) its mass. Its position becomes
  the mesh position, so a moved face moves the node the solver starts from. Beams the
  file already has keep their rest length, so the move is a deformation the beam pulls
  back.
- Any other vertex is appended. It copies the mass of the chassis node it follows, and
  it joins every group that contains that node. Each mesh edge that is not already a
  beam becomes one, at the mesh length, using the named beam material.
- `MassFrom::Panel` lumps `area * thickness * density` onto the face's vertices. On a
  chassis that lump is added to the file mass. On a free mesh it is the whole mass.
  A free mesh has no chassis mass to inherit.
- The solver's plane contact is unchanged. A skin vertex that starts through a wall is
  a node, so the contact rule moves it and the new beam pushes on the chassis. No solver
  file is modified for this.
- `Coupled::pose` copies solver node positions back onto the skin and keeps the faces
  and the paint. That posed skin is not `Editor::pose`: the nose node is not the chassis
  node plus the rest offset once the beam and the wall have moved it.

`pipeline::run` extrudes the nose and compiles it with `MassFrom::Inherit`. The same
function compiles a free panel that never came from a car file.

**Paint (m3).** A face has a material name and a linear RGB paint, each channel finite
and in 0..=1. One name has one paint. `write_mesh` uses the lowest version that holds
the mesh:

```
bsm 1
vert <i> <x> <y> <z>
face <i> <v> <v> <v> ...
```

`bsm 1` has no materials. Loading it sets every face to `default` at paint `0.75 0.75 0.75`.
A `bsm 2` file that only restates that paint is written back as `bsm 1`.

```
bsm 2
material <name> <r> <g> <b>
vert <i> <x> <y> <z>
face <i> <material> <v> <v> <v> ...
```

Names are letters, digits and `_`, starting with a letter or `_`. Material lines come
before verts, in first-use order when written. A material that no face uses is refused,
and so is a second line with the same name. An extrude copies the face's material onto
the new side faces and leaves it on the cap. Paint is not mass and not a beam material:
`tests/skin.rs` compiles the same panel before and after a repaint and gets the same
nodes and beams.

The line rules match `.bsn`: one record a line, one space between tokens, `\n` only, a
final newline, blank lines and `#` comments ignored. `parse_mesh` refuses a bad version
by naming `bsm 1` and `bsm 2`.

## Sculpting

`sculpt::apply` is one undo step on the same editor (`Editor::displace`), then the
same `compile` / `pose` pair. Nothing calls it unless the program does. Select, move,
extrude, paint, the solver and the lap timer are unchanged.

- A radius brush moves vertices inside a sphere. [`sculpt::falloff`] is a Hermite
  smoothstep of `1 - dist/radius`: 1 at the centre, 0 at and beyond the radius, flat
  at both ends. Vertices outside the sphere do not move.
- [`sculpt::Brush::Inflate`] moves along the average of the outward unit normals of
  the faces that use the vertex. [`sculpt::Brush::Stroke`] moves along one tangent,
  the same vector for every vertex, and its length is the strength at the centre.
- [`sculpt::Brush::Smooth`] moves each vertex toward the average of its neighbours
  on the face edges. Every vertex is computed from the positions before the stroke,
  once. Face index loops are not reordered. A large stroke can still fold a face
  geometrically. This slice does not split faces or remesh, so the beam count stays
  the one `compile` already builds from the edges.
- [`sculpt::Stroke::mirror_z`] copies a displacement from a vertex at z > 0 onto the
  vertex whose position is exactly `(x, y, -z)`, and flips the z component. The
  negative side is not brushed on its own. A vertex on z = 0 moves only in x and y.
  Pairing compares `f64` bits. A brushed vertex with no partner is refused, and so
  are two vertices at the same position. This is not a tolerance weld.
- The stroke refuses a non-finite centre, a radius that is not finite and > 0, a
  zero inflate or tangent, a smooth amount outside (0, 1], a brush that hits nothing,
  and a displacement that would make a face edge's length not finite or not > 0.
  `compile` uses that same length test. A refusal does not push undo and does not
  clear redo.

What this is not: an interactive sculpt, dynamic topology, multiresolution, or a
5-million-polygon brush. Those need the brush engine and the mesh kernel, which are
not in this repo. There is no viewport stroke and no CLI flag.

## Procedural track

`track_mesh::generate` builds a mesh from a [`track::Track`]. The lap authority stays
the `.track` centreline (`docs/FORMAT.md`). The games keep loading `.track` files.
Banking, curb width, grass width and wall height are arguments of [`track_mesh::Ribbon`].
They are not new file keys, and `.track` stays version 1.

- The centreline, each point's width (including a point's own width), the start
  index, the checkpoints and the grid distance are copied onto the result. A generated
  oval still answers one gate crossing the way `scenarios/tracks/oval.track` does.
  The mesh is not read by the lap timer.
- Stations use `Track::tangent`, the same tangent as the lap gate. A sharp corner's
  cross-section follows that diagonal. It is not a mitered constant-width offset.
- The asphalt ribbon is as wide as the driving line. Outside it, on each side, is a
  curb strip, a grass strip and a barrier. Positive banking raises the right edge.
  Right is `(-tz, tx)`: with a tangent of +x, right is +z. The barrier is extruded
  from the outer grass edge along the road's upward normal, not along world up.
- Faces are `bsm 2` paint, in first-use order `asphalt`, `curb`, `grass`, `barrier`.
  The colours are chosen (0.15 0.15 0.16, 0.9 0.2 0.15, 0.25 0.5 0.2, 0.8 0.8 0.82),
  not measured. Paint is not mass. `skin::compile` can turn the same mesh into nodes
  and beams. Each barrier face also becomes an infinite `collide::Plane` whose normal
  points into free space, toward the driving line. That is the plane the cars already
  hit. The plane does not stop at the ends of the segment. Curb and grass are paint
  only. They are not colliders.
- The generator refuses a ribbon whose outer or asphalt edges meet themselves or
  each other, and a zero-length edge of those polylines. A notch whose two prongs
  stand closer than the two barrier edges is one such case. A sampled circle wider
  than its radius does not make those polylines cross: the inner edge is a smaller
  loop, and the driving line is on the wall side of it, which the next check
  refuses. Banking outside (−π/2, π/2) is refused because it would flip the
  cross-section onto the wrong side of the wall. A barrier whose Newell plane
  leaves the driving line (either end of the segment, or the midpoint) within
  1e-8 m of the wall or on the wall side is refused. A uniform bank inside the
  range keeps that distance, because the wall is offset along the same
  cross-section it is extruded on. A twist between two stations can still lean a
  wall over the line, and that is refused. At most 12_500 centreline points,
  which is 100_000 vertices, the mesh parser's cap.

What this is not: the surface the car drives on. The race still uses the flat
centreline and the ground plane at y = 0. It is not a node graph, and it does not
save a reusable asset with exposed parameters. A `.track` version that stores
banking, and a vehicle that rides the ribbon, are not in this change. The Broadsword
node-graph and sculpt-brush milestones (capability nodes 1.7, 2.2, 3.6 and 3.7) are
still open there. This crate does not run a crash pulse from either feature, so the
Accent 7504 and Rio 7751 results are not an input to it.
