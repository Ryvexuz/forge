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

Notes say in words what was missing or had
to change, such as a picture that was not found. Studio shows them after the import.

## What does not

Lamps and cameras, NURBS, point caches, coat, sheen and glass, and face shapes that lie between two others are
left out. More than four joints on a corner become the strongest four.

## Which way things look

Everything is in metres with Y up, whatever the other program used. Figures, and movements for them, are turned to
look towards -Z like those of the engine. Where the joints of their left and right sides are says how they stand, so
the names have to tell the sides: `LeftArm`, `arm_l`, `Bip01 L UpperArm` and the like. Without such names a figure
stays as it was made, and so does everything without joints.

Figures of glTF files are turned in the same way when they come into a project (`turned`), together with their
movements. A `.gltf` that was turned becomes one `.glb` with its buffers and pictures inside; those that look the
right way already, and everything else, stay the files they were. In a folder that comes in, the buffers and pictures
beside such a `.gltf` come along, as other models may use them.

## When the original changes

Studio remembers where a file came from. When it is different there, its details say so, and **Bring In Again** puts
the new version in the place of the old one, for every level that uses it. This can be undone.
