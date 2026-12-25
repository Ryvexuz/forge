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

`sha256` and `bytes` make sure that a level gets the very files it was made with. Nobody has to write them:
`broadsword-game --level levels/yard.bslevel --refresh` adds and corrects them in every level of the folder
and leaves the rest of the text as it is. The level editor does the same by itself.

## Lines

| Block | Lines |
|---|---|
| `world` | `size`, `gravity`, `wind`, `sky-top`, `sky-horizon`, `sky-ambient`, `sky-texture`, `sun`, `fog`, `parts`, `layer`, `remember`, `navigation`, `nav-area`, `property` |
| `terrain` | `size`, `height-scale`, `surface`, `file`, `stamp`, `heights`, `row`, `layer`, `mix`, `mix-row` |
| `asset NAME KIND "path"` | `sha256`, `bytes`. Kinds: `model`, `texture`, `sound`, `sound-bank`, `script`, `animation`, `effect`, `font`, `ground`, `data` |
| `prefab NAME` | `node ID "name"` blocks. One node has no parent and is the root |
| `node`, `entity` | `parent`, `position`, `rotation` (quaternion x y z w) or `rotation-degrees`, `scale`, and the components below |
| `entity` | also `always` and `layer NAME`, see [Parts and layers](#parts-and-layers) |
| `entity` that is a copy | `copy-of PREFAB`, then `override NODE ...` with any component line, a placement, `param`, or `without COMPONENT` |

A child is placed in its parent's space, and the scales are multiplied along the child's own axes. Under a parent that is both turned
and stretched unevenly this leaves out the skew that an exact product would have.

Components: `model ASSET [animation "clip" | graph ASSET]`, `collider box|sphere|capsule|mesh ... static|dynamic
MASS|kinematic|character MASS|sensor [friction] [bounce] [offset]`, `breakable ...` (see
[Breaking](#breaking)), `light directional|point|spot ...`, `effect ASSET [amount A] [size S] [speed S] [tint R G B OPACITY]`,
`sound ASSET [event "name"] ...`, `reverb sphere R | box X Y Z [decay] [damping] [wet] [send] [fade]
[priority]`, `camera ...`, `walker ...`, `nav-link ...`, `nav-volume ...` (see
[Navigation](#navigation)), `spawn GROUP`, `script ASSET` followed
by `param` lines, `tags ...`, `property`. A `character` has to be a capsule. It stays upright, and
its game moves it.

`property` and `param` values have a type: `bool`, `number`, `text`, `vec3`, `entity` or `asset`.
Inside a prefab, `entity 2` means node 2 of the same prefab.

## Parts and layers

A level that says nothing about this is loaded as a whole. In the `world` block:

```text
parts 128 reach 384 far 2000 memory 1024
layer market
layer night off
remember
```

- `parts CELL [reach METRES] [far METRES] [memory MIB]` cuts the level into squares of `CELL` metres.
  The engine does that by itself, from the places of the entities, so the file stays one list in the
  order of ids. Everything within `reach` of a player is loaded (usually three cells). Up to `far`,
  simple stand-ins are drawn; without it there are none. `memory` is what models and sounds may take
  before those that nothing uses are freed (usually 1024 MiB).
- `layer NAME [off]` names a group of entities that scripts switch on and off.
- `remember` keeps what changes in the level in the saved game.

In an `entity` block, `always` keeps the entity loaded wherever the players are, and `layer NAME` puts
it into a layer. Both count for the outermost entity. What hangs on it is loaded together with it.

## Navigation

A level without a `navigation` line has none, and pays nothing for it. With one, the engine works
out where walkers can stand and leads them there. In the `world` block:

```text
navigation radius 0.4 height 1.8 climb 0.35 slope 50
navigation giant radius 1.2 height 3 climb 0.6 slope 40 cell 0.3
nav-area mud cost 4
```

- `navigation [NAME] radius R height H climb C slope D [cell S]` is a size of walker with a surface
  of its own, up to four. The first is the one a walker or a script gets that names none, and only
  it may go without a name. `climb` is the highest step it walks up, `slope` the steepest ground in
  degrees. `cell` is the width of the squares the ground is measured in; without it, half the radius
  and at most 0.25 m. Finer is more exact and takes longer to build.
- `nav-area NAME cost N` is a kind of ground where a metre costs N times as much as ordinary ground,
  from 1 to 1000, so walkers go around it when that is shorter for them. Ordinary ground is called
  `ground`.

The ground walkers stand on is the terrain and the colliders that are `static`, or `kinematic` and at
rest. A kinematic thing that moves is walked around, and becomes ground where it comes to rest. So a
door is a kinematic box. Things that are `dynamic` and characters that do not walk by themselves are
walked around.

In an `entity` or `node` block:

- `walker speed S [acceleration A] [priority P] [size NAME]` walks by itself where a script sends it.
  It needs a `character` or `kinematic` collider no bigger than its navigation size. `acceleration`
  is 12 without one. Walkers give way to those with a higher `priority` (0 to 255).
- `nav-link end X Y Z [one-way] [area NAME] [cost N]` is a way from the entity to `end` (in the
  entity's own space) that walking does not find: a jump, a ladder. Both ends have to be on ground.
  It goes both ways unless it says `one-way`. `cost` is added to its length.
- `nav-volume box X Y Z (area NAME | blocked)` gives the ground inside the box around the entity
  another kind, or makes it impassable. The box turns with the entity around the vertical.

## Breaking

`breakable` lets the model of an entity come apart where it is hit. The model has to enclose a solid,
and the collider has to be `static` or `dynamic`. In an `entity` or `node` block:

```text
breakable chunks 40 again 4 strength 600 density 2400 bears 200000 held bottom seed 3 inside rock color 0.5 0.5 0.5 dust puff sound crack
```

- The first words say how it breaks: `chunks N` into N lumps like stone, `shards N` into N pieces that
  are small in the middle like glass, `planks WIDTH LENGTH` into boards along its longest side, `bricks
  LENGTH HEIGHT DEPTH` into courses. All sizes are in metres.
- `again N` breaks each of those pieces into N smaller ones under blows two and a half times as
  strong. One object can have 5,000 pieces in the end.
- `strength` is the impulse that parts two pieces, in newton seconds per square metre that they share.
  Weak concrete is about 600.
- `density` is in kilograms per cubic metre. A `dynamic` collider says the mass itself.
- `bears` is the stress in pascals that joints stand under the weight of the object. Without it
  everything stays up that still hangs together.
- `held` is `bottom`, `top` or `edges` for what is `static`, and `loose` for what is `dynamic`. Pieces
  that nothing connects to what is held fall.
- `inside` is a picture for the faces that breaking lays open, `color` is multiplied with it. `dust` is
  an effect and `sound` a sound or an event of a sound bank, both played where it breaks.

Everything after the pattern can be left out, except `held` for what is `static`.

The model is cut in the size that the entity has in the level, so scripts cannot give it another one.
What broke stays broken when its part of the level sleeps, and in saved games. Walkers go through the
holes and around the pieces that lie still. Characters walk over loose pieces that are smaller than a
cube of 25 cm, and those vanish after ten seconds.

## Lamps

A picture shows up to 512 lamps, those that can reach something in view, nearest first. Each part of
the picture only pays for the lamps that reach it, so a `range` no longer than needed keeps a level
fast. With `shadows` a lamp casts shadows, which takes six shadow maps for a `point` and one for a
`spot` whose outer angle is below 68 degrees. The maps stay until something in reach of the lamp
moves. There is room for 42 point lamps with shadows at once, and beyond that the least important
ones go without.

## Sky

`sky-texture ASSET` surrounds the level with a picture that is twice as wide as high, and lights it.
A Radiance `.hdr` file can be brighter than white, so its sun or lamps give as much light as they did
where it was taken. In a `.png` or `.jpg` nothing is brighter than 1. Without a picture the sky is
painted from `sky-top` and `sky-horizon`.

## Ground

Heights are a grid of points over the whole terrain, `row` by row along z, each from low to high x.
Up to 8 `layer NAME [tile METRES] [color R G B] [roughness R] [texture ASSET] [normal ASSET]` lines
say what the ground is made of. `mix COLUMNS ROWS` is a second grid, which may be finer or coarser
than the heights. Its `mix-row` lines hold two hexadecimal digits for every layer at every point, in
the order of the `layer` lines. They add up to 255. Without `mix` the first layer covers everything,
and without layers the game chooses a look by `surface`.

Ground with more than 1,025 points along a side is in a file of its own. `file ASSET` names it, an
asset of the kind `ground` (`.land`), and takes the place of `stamp`, `heights` and `mix`. It holds
heights, the mix and holes in tiles of 128 by 128 cells, at several levels of detail, so that a game
only reads what is near. `size` stays the side in metres and `layer` lines stay here, as many as the
file has. The format is described in [`land.rs`](../src/land.rs): up to 32,768 cells along a side,
heights up to 16,000 m in steps of 1/512 m.

## Assets

Paths are relative to the project folder and use `/`. Refused, each with a message: absolute
paths, `..`, links that lead out of the folder, names Windows cannot store, two entries for one
file, files whose size or SHA-256 differs, and files that are too large (scripts, effects and screens 1 MiB,
animation graphs and sound banks 16 MiB, textures and sounds 256 MiB, models and data 1 GiB, 16 GiB per level). A model, animation
graph, effect or screen that points at other files needs those in the table too.

`Asset::from_file` measures a file for the table. `LevelDocument::verify_assets` checks all of
them. `LevelDocument::read_asset` checks the bytes it returns.

## Limits

Cells at least 8 m wide, a `reach` of at most 32 cells, 64 layers of entities, four navigation sizes
and 63 kinds of ground besides `ground`.

100,000 entities in the file, 400,000 after prefabs are unfolded, 1,000 nodes per prefab, 64
parents above an entity, 64 MiB per file. A prefab cannot contain another prefab.
