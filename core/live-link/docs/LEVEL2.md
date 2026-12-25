# Level format version 2

`live_link::level_document::LevelDocument` reads and writes it. The first line is `BSLEVEL 2`.
`LevelDocument::from_text` also reads `BSLEVEL 1` files and converts them; `PlayableLevel` keeps
reading version 1 as before.

## Rules of the text

- One fact per line. Words are separated by spaces, text is in double quotes with JSON escapes.
- `level`, `world`, `terrain`, `asset`, `prefab`, `node` and `entity` start a block. Indentation
  is for people only.
- `#` starts a comment. Comments are lost when an editor saves the file.
- Saving always gives the same text for the same level: assets and prefabs by name, entities by
  id, numbers in the shortest form that reads back exactly. Changing one value changes one line.
- Units are metres, kilograms, seconds and degrees. +Y is up. Cameras, lights and characters look
  along -Z.

## Example

```text
BSLEVEL 2

level "Key and door"

world
  size 40 12 40
  gravity 0 -9.81 0
  sky-top 0.18 0.36 0.72
  sky-horizon 0.62 0.74 0.88
  sky-ambient 0.3
  sun -0.4 -1 -0.3 color 1 0.96 0.9 intensity 3 shadows
  fog 0.5 0.5 0.6 density 0.02 start 10

asset coin model "models/coin.glb"
  sha256 <64 hexadecimal digits>
  bytes 18204

asset spin script "scripts/spin.luau"
  sha256 <64 hexadecimal digits>
  bytes 211

prefab coin
  node 1 "Coin"
    model coin
    collider sphere 0.4 sensor
    script spin
    param speed number 90
    tags pickup

entity 1 "First coin"
  position 2 1 -3
  copy-of coin
  override 1 param speed number 180
```

## Lines

| Block | Lines |
|---|---|
| `world` | `size`, `gravity`, `wind`, `sky-top`, `sky-horizon`, `sky-ambient`, `sky-texture`, `sun`, `fog`, `property` |
| `terrain` | `size`, `height-scale`, `surface`, `stamp`, `heights`, `row`, `layer`, `mix`, `mix-row` |
| `asset NAME KIND "path"` | `sha256`, `bytes`. Kinds: `model`, `texture`, `sound`, `sound-bank`, `script`, `animation`, `effect`, `font`, `data` |
| `prefab NAME` | `node ID "name"` blocks. One node has no parent and is the root |
| `node`, `entity` | `parent`, `position`, `rotation` (quaternion x y z w) or `rotation-degrees`, `scale`, and the components below |
| `entity` that is a copy | `copy-of PREFAB`, then `override NODE ...` with any component line, a placement, `param`, or `without COMPONENT` |

A child is placed in its parent's space, and the scales are multiplied along the child's own axes. Under a parent that is both turned
and stretched unevenly this leaves out the skew that an exact product would have.

Components: `model ASSET [animation "clip" | graph ASSET]`, `collider box|sphere|capsule|mesh ... static|dynamic
MASS|kinematic|character MASS|sensor [friction] [bounce] [offset]`, `light
directional|point|spot ...`, `effect ASSET [amount A] [size S] [speed S] [tint R G B OPACITY]`,
`sound ASSET [event "name"] ...`, `reverb sphere R | box X Y Z [decay] [damping] [wet] [send] [fade]
[priority]`, `camera ...`, `spawn GROUP`, `script ASSET` followed
by `param` lines, `tags ...`, `property`. A `character` has to be a capsule. It stays upright, and
its game moves it.

`property` and `param` values have a type: `bool`, `number`, `text`, `vec3`, `entity` or `asset`.
Inside a prefab, `entity 2` means node 2 of the same prefab.

## Ground

Heights are a grid of points over the whole terrain, `row` by row along z, each from low to high x.
Up to 8 `layer NAME [tile METRES] [color R G B] [roughness R] [texture ASSET] [normal ASSET]` lines
say what the ground is made of. `mix COLUMNS ROWS` is a second grid, which may be finer or coarser
than the heights. Its `mix-row` lines hold two hexadecimal digits for every layer at every point, in
the order of the `layer` lines. They add up to 255. Without `mix` the first layer covers everything,
and without layers the game chooses a look by `surface`.

## Assets

Paths are relative to the project folder and use `/`. Refused, each with a message: absolute
paths, `..`, links that lead out of the folder, names Windows cannot store, two entries for one
file, files whose size or SHA-256 differs, and files that are too large (scripts and effects 1 MiB,
animation graphs and sound banks 16 MiB, textures and sounds 256 MiB, models and data 1 GiB, 16 GiB per level). A model, animation
graph or effect that points at other files needs those in the table too.

`Asset::from_file` measures a file for the table. `LevelDocument::verify_assets` checks all of
them. `LevelDocument::read_asset` checks the bytes it returns.

## Limits

100,000 entities in the file, 400,000 after prefabs are unfolded, 1,000 nodes per prefab, 64
parents above an entity, 64 MiB per file. A prefab cannot contain another prefab.
