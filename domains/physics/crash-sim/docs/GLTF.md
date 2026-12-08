# glTF frames for Broadsword graphics v2

`crash-sim gltf` writes the deformed body as glTF 2.0 so Broadsword's graphics v2 loader can shade it. The two crates share a file and nothing else. This crate does not link the renderer, and the renderer does not link this crate.

Graphics v2 lives on Broadsword branch `render-master` at merge `78fd6a3` (PR #1, "Graphics v2: metallic-roughness PBR, glTF, and soft shadows"). On that branch the crate root is the renderer (`src/gltf_load.rs`, `docs/API.md`). The directory player is `src/dir_play.rs` on the same branch (PR #5, merge `191b3f4`, and PR #8, merge `238a9c2`). It parses this manifest and opens only the frames the manifest names. `ROADMAP.md` on Broadsword `main` still says graphics v2 is unmerged on `cursor/graphics-v2-pbr-785a` and that the crash-sim viewport draws CSV lines. That row is stale.

`load_gltf` from that merge accepted a cube frame, a `box.bsn` skin and a `--beams` frame written by this exporter, and `render_pbr` shaded a non-empty picture of each. That check is not in Broadsword's tests. The loader's rules, which the writer follows:

- asset version `2.0`, one default scene, one node, one mesh
- primitive mode `4` (`TRIANGLES`)
- `POSITION` and `NORMAL` as float `VEC3`, indices as unsigned short (`5123`) or unsigned int (`5125`), little-endian
- one buffer, embedded as a `data:application/octet-stream;base64,` URI, so the file does not ask the loader to open a neighbour on disk
- metallic-roughness `baseColorFactor` (linear), `metallicFactor`, `roughnessFactor`, `alphaMode` `OPAQUE`, `doubleSided` false
- the node has no translation, rotation or scale, so the mesh positions are world metres, y up, the same axes as the sim

`load_gltf` ignores animations, skins, morph targets and punctual lights. A single animated glTF would show the bind pose. This export therefore writes one static file per output step.

## Command

```
crash-sim gltf --out <dir> --duration <s> [--body <file.bsn>] [--dt <s>] [--substeps <n>] [--gravity <m/s^2>] [--drop-height <m>] [--no-tilt] [--beams] [--radius <m>]
crash-sim gltf --out <dir> --replay <file.rpl> --body <file.bsn> [--beams] [--radius <m>]
```

`--duration` is required for a run, so a 5 s default does not dump hundreds of files by surprise. `--dt` defaults to 0.01, `--substeps` to 10 and `--gravity` to 9.81, the CSV defaults. `--drop-height` and `--no-tilt` are the starter cube's flags and are refused together with `--body`.

A run with no `--body` is the starter cube (`Sim::new` after `Config::validate`). A body with no wheels uses `Sim::from_body`. A body with wheels uses `Sim::from_car`, so the chassis feels the suspension, and the file still contains only the chassis. There is no `--solver` flag: the run is symplectic Euler, the CSV default. `export_sim` will encode whatever `Sim` it is given, including one built with another solver.

A `--replay` is not stepped. Frame `i` is replay frame `i`, and node `i` is body node `i` in file order. The body's rest positions, not frame 0, choose the connectivity, so a crushed pose keeps the rest triangles.

Stdout is one line, `frames=<n> structure=<name> dt=<seconds>`, and the process exits 0. A bad flag, a refused run (including a duration of more than 2000 frames), or a refused body exits 2 and writes no file. The directory is created on success. `manifest.txt` and `frame_NNNNNN.gltf` are overwritten. Any other name in the directory is left in place. A shorter run written into a directory that already holds a longer one therefore leaves the old higher-numbered `frame_NNNNNN.gltf` files on disk. A player has to stop at the `frames` count in `manifest.txt`.

`manifest.txt`:

```
gltf-replay 1
dt <seconds>
frames <n>
nodes <n>
structure skin|cube|beams|mesh
```

The same `dt`, frame index, structure name and node count are repeated in `asset.extras` of each file. `asset.generator` is `crash-sim gltf-replay 1`.

`parse_gltf_manifest` on the player accepts this shape and refuses anything else. Five records, in this order, with no blank line and no carriage return. A missing final newline is still accepted; the file this exporter writes ends with a newline. `dt` is one token and a finite number greater than 0. `frames` is a whole number from 1 to 2000, counting the pose at t = 0. `nodes` is a whole number from 1 to 100000, the body's node count, kept as written even when a skin omits an interior vertex. `structure` is one token of at most 32 characters: a letter, then letters, digits, `_` or `-`. This exporter writes `skin`, `cube`, `beams` or `mesh`. A listed frame larger than 32 MiB is refused by the player before it is parsed, and this exporter refuses that frame as well.

## What the triangles are

| `structure` | When | Triangles |
| --- | --- | --- |
| `skin` | The rest positions are an axis-aligned rectangular lattice (`mesh::skin_from_lattice`). `box.bsn`, `car_basic.bsn` and the untilted cube. | Outer quads, each split on the first diagonal. Counter-clockwise from the outside. |
| `cube` | Eight nodes, not a lattice, whose beams include the twelve edges of the bit-numbered cube (node `i`: x = bit 0, y = bit 1, z = bit 2). The tilted starter cube and `cube.bsn`. | The six faces, two triangles each. The face and body diagonals are beams in the sim and are not drawn. |
| `beams` | Anything else, or `--beams` on a skin or a cube. | One 3-sided prism per beam, eight triangles, radius `--radius` (default 0.02 m, must be finite, > 0 and <= 1). |
| `mesh` | `structure_from_mesh` only. The CLI does not read a `.bsm`. | The mesh's own faces, fanned from the first vertex. |

A lattice vertex that is not on the outer surface (the centre of a 3×3×3 grid) is absent from a `skin` file. A severed beam (`Sim::broken`) is omitted from a `beams` frame, and so is a beam whose two ends are the same point or whose prism collapses when stored as f32. Neither changes a `skin` or `cube` frame. `rpl 1` has no break list, so a replay draws every beam that still has length.

Materials are factors, not a measured paint library:

- skin, cube and an unpainted mesh face: name `default`, linear base colour 0.75 grey, metallic 0, roughness 0.5
- a painted face passed to `structure_from_mesh`: the face's linear RGB, metallic 0, roughness 0.5, the face's material name
- a beam: name `beam`, linear base colour (0.55, 0.56, 0.58), metallic 1, roughness 0.35

Those roughness and metal numbers are chosen so a dielectric skin and a metal strut are different materials. They are not a measurement of paint, steel, glass or rubber. Glass and rubber are not assigned.

Positions in the file are the f32 values of the f64 node positions (IEEE cast, little-endian in the buffer). A value that is not finite, or that does not fit in f32, is refused.

## What this does not do

- It does not change a solver step. `export_sim` calls `advance` and `check` and then reads `pos` and `broken`. Accent 7504 and Rio 7751 are not opened, and Rio is not a tuning input.
- It does not draw wheels, the ground, a track, a camera or a light. A car file's wheels are simulated by `Sim::from_car` and left out of the mesh. The loader has no punctual-light pass that this file could drive; the picture's light, sky, exposure and camera are chosen by whoever calls `render_pbr`.
- It does not read a `.bsm`, an extruded nose or a sculpt. A body whose rest pose is still a rectangular lattice exports that lattice. A body that is no longer a lattice exports beam prisms (`--beams` forces prisms even for a lattice).
- It does not follow a broken skin edge. The skin keeps its rest triangles after a beam breaks.
- It does not write an animation, a skin, a morph or a `.glb`. One frame per file is the subset the current loader draws.
- It refuses more than 2000 frames (counting t = 0), including a duration whose step count does not fit in an integer (`--duration 1e20` exits 2, it does not panic). It also refuses more than 100 000 nodes, 100 000 triangles in the un-broken structure, or a single frame whose file would be larger than 32 MiB. A zero-length beam is skipped. A frame is refused when no triangle remains (every beam broken or collapsed, or every face degenerate), and no earlier success is returned: the function either returns the whole directory's text or an error. A write that fails halfway can leave a partial directory. A successful shorter export does not delete stale higher frame files; the manifest count is the run.
- It does not shell out to the renderer or to FFmpeg. The existing `encode_mp4` path is the point-sprite replay and is unchanged.

## The directory player

`play_gltf_directory` reads `manifest.txt`, calls `load_gltf` on each listed `frame_NNNNNN.gltf`, and passes those primitives to `render_pbr`. The camera, `PbrLight`, `ImageLight` and image size belong to that caller. The manifest does not store them. `nodes` is kept as written. A skin that omits an interior vertex still records the body's node count, and the player does not recount the mesh. This crate does not link the renderer.

`docs/API.md` on `render-master` describes that player and still names the CSV line replay as the crash-sim viewport. The directory player reads these files. It does not replace that viewport.

Still open on the renderer, and not claimed here: Khronos sample-viewer parity (roadmap node 2.5), TAA, bloom, a GPU path, normal maps, clearcoat, transmission, alpha blending, and a captured HDR. The metallic-roughness numbers above are inputs to that shader, not a check that the shader matches a reference photo.
