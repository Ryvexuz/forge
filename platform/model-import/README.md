# Models from other programs

Reads FBX and OBJ and makes the GLB files that levels here use. Studio does this by itself when such a file is
brought into a project, by **Bring In Files…** or dropped on the window. For a folder of its own, or in a script:

```text
cargo run --release -p model-import --example convert -- figure.fbx figure.glb 1024
```

The number at the end is the longest side that pictures may have, 4096 without it.

## What comes along

| | |
|---|---|
| Files | FBX binary and text from version 3.0 on, OBJ with its MTL |
| Shapes | Triangles and larger faces, normals, two sets of picture places, colours of corners, whatever is placed several times |
| Figures | Skeletons, the four strongest joints of each corner, face shapes |
| Movements | Every take, 30 pictures a second, without keys that change nothing. A take without a name of its own ("Take 001") gets that of the file |
| Materials | Those after Phong and the physically based ones of 3ds Max, Maya and Blender: colour, metal, roughness, glow, see-through, relief |
| Pictures | PNG, JPEG, TGA and BMP, in the file, where the file says or in a folder nearby. Shine becomes roughness, height becomes relief |

Everything is in metres with Y up, whatever the other program used. Notes say in words what was missing or had
to change, such as a picture that was not found. Studio shows them after the import.

## What does not

Lamps and cameras, NURBS, point caches, coat, sheen and glass, and face shapes that lie between two others are
left out. More than four joints on a corner become the strongest four. Figures stay turned the way they were made,
which is mostly towards +Z, while those of the engine look towards -Z: turn them in the level.

A file is read once. When the original changes, bring it in again.
