# Materials of nodes

A `.bsmat` file says what a surface looks like as nodes that are connected, without a line of shader code. It is
JSON. What has its usual value can be left out.

```json
{
  "format": "material",
  "version": 1,
  "parameters": [
    { "name": "paint", "type": "color", "value": [0.1, 0.3, 0.8, 1] },
    { "name": "rust", "type": "number", "value": 0.4, "range": [0, 1], "about": "How much of it rusts" }
  ],
  "nodes": [
    { "id": 1, "kind": "noise", "set": { "scale": 3, "detail": 5 } },
    { "id": 2, "kind": "parameter", "set": { "name": "rust" } },
    { "id": 3, "kind": "parameter", "set": { "name": "paint" } },
    { "id": 4, "kind": "choose", "in": { "a": "2", "b": "1" }, "set": { "then": 1, "else": 0 } },
    { "id": 5, "kind": "mix", "in": { "a": "3", "share": "4" }, "set": { "b": [0.25, 0.08, 0.03] } }
  ],
  "output": { "in": { "color": "5" }, "set": { "roughness": 0.6 } }
}
```

`in` is where the value of an input comes from: `"5"` is the first output of node 5 and `"5.alpha"` another one. `set`
has the values of inputs that nothing is connected to, and the options of a node. A node can also have a `name` and the
place `at` where its box stands. `notes` are frames with words around some boxes. Colours are linear.

| Field | Usual | Meaning |
|---|---|---|
| `blend` | `solid` | `cut` has holes where the alpha is below `cut` (0.5), `blended` covers as much as the alpha says, and `own` does what the material of the model does |
| `sides` | `own` | `front`, `both`, or as the material of the model |
| `unlit` | false | No light falls on it, and it shows its colour as it is |
| `reach` | 1 | Metres that the offset moves anything at most. It is not moved further. Larger ones cost shadows and make models count as in view that are not |

## Touch

`"touch": { "grip": 0.9, "step": "sounds/step_stone.wav", "hit": "sounds/hit_stone.wav", "dust": "effects/dust_stone.bsfx" }`
says what the surface is like for whoever steps on it, hits it or drives over it. All of it can be left out. `grip` is how
well tyres hold, 1 as on a dry road, and goes by the friction of the collider without it. The physics follow it. The game
plays none of the rest by itself: a script finds it as `material` where a ray, a blow or a wheel meets the thing
([Ground](../../game-script/README.md#ground)). How hard it is to slide on it and how far it throws back belongs to the
collider. A thing with several materials is like the one of its whole model, or else like the first.

## Parameters and instances

A parameter is a `number`, a `color`, a `vector` or a `picture`. Pictures say how they are read: `"as"` is `color`,
`data` for numbers such as roughness, or `relief` for a normal map, and `"wrap"` is `repeat`, `mirror` or `clamp`. Paths
start at the folder of the file. A color has three or four numbers, and is not see-through with three.

An instance is a file that only has other values. It can be one of an instance again:

```json
{ "format": "material", "version": 1, "of": "painted.bsmat", "values": { "paint": [0.8, 0.1, 0.1], "rust": 0.9 } }
```

It costs nothing to compile, because the shader is the one of what it is made from.

## On the things of a level

`model crate material painted` puts it on the whole model, and `model crate material painted on "Lid"` in place of the
material of that name. A level can have both; see [LEVEL2.md](../../../core/live-link/docs/LEVEL2.md). Scripts do the same
with `entity:set_material`, and change parameters for one thing with `entity:set_material_value`, at once or over some
seconds. A cutscene has them as values that begin with `material.`, such as `material.rust`. What the server's scripts do,
all players see, and saved games keep it.

## On the ground

A `layer` of the ground can wear a material with a node `surface`: `layer Path material gravel`. The ground has a shader of
its own for up to eight layers, so it takes only the first of these nodes with its pictures, `size`, `cells`, `scale`, `turn`,
`strength` and `depth`, as they are in the node or as a parameter gives them directly. A parameter `tint` colours it, `dirt` and
`dirt_color` put dirt into its hollows and in patches, and `touch` counts. The nodes behind it do not.

## Surfaces from pictures

The node `surface` reads three pictures at once: colour, relief, and one with occlusion in red, roughness in green and height
in blue. It lays them from three sides of the world, so the model needs no coordinates, and most places need only one side.
Its picture stands upright on walls, and its top is towards -Z on what lies.

What repeats is seen at once, so nothing does:

- `loose`, for concrete, soil or bark, lays patches of the picture beside each other, each from another place in it, and
  blends them in a narrow seam (hex tiling, Mikkelsen 2022).
- `tiles`, `bricks` (each second row by half a piece), `boards` (each row by chance) and `roof` (as bricks, with rows that go
  up the slope) take pictures of a plain grid with `cells` pieces across and up, and pick another piece for each place.
  That needs one look at each picture. The joints have to lie on the edges of the pieces and be alike.

With `moves` at 1 the surface goes along with its thing, as on a door or a crate that somebody pushes. Otherwise it goes on
from one thing to the next, as on walls that stand side by side.

`piece` is another number from 0 to 1 for each of them and `broad` one for patches of some metres, to make some brighter than
others. `height` is for dirt, which lies low, and wear, which does not. Where the relief is too small to be seen it makes the
surface rougher instead, so that it does not sparkle.

A plain picture repeats, unless `repeats` of its node is `no`. `picture`, `relief`, `triplanar` and `triplanar_relief` then lay it as
`loose` does. That is for large surfaces with pictures that have no joints, and [costs more](../../gpu/README.md#materials-of-nodes),
because where patches meet it takes two or three looks at the picture instead of one.

`along` at 1 lays the surface by the second coordinates of the model, which then are metres: across, and back from the
beginning. Stones turn with a road like that. The roads of a level have such coordinates, and set a parameter `along` to 1
in the material that they wear. A road without beginning and end has one place where its rows do not meet evenly.

### Real depth

`depth` is how many metres lie between the lowest and the highest that the third picture knows. The view then goes on into
the surface until it meets something, so stones hide the joints behind them, and they shade them from the sun. All outputs
are those of the place where the view ends. At 0, as without the word, the surface is flat and costs what it always did. A
joint is about two thirds of the depth in most pictures: 0.016 is right for bricks, 0.035 for rough stones.

It is for what is seen from close by. Where the depth is less than three pixels it fades, and with the quality `low` it is off.
The model itself stays as it is: its outline is straight, things stand on the plane of the highest stones, and lamps do not
throw the shade of a stone. Where a layer of the ground goes over into another it gets flat.

## Edges, corners and the foot

The node `edges` knows where the flat sides of a model end, without a picture and without anything painted on it. A side is
flat if its triangles and its normals are, so it needs corners of its own, as programs export them for hard edges. It has an
edge where the model turns away by more than 30 degrees, and a corner where it turns up. Where it goes over into a
curve, or into the next side at a smaller angle, there is neither. Three things to know:

- It takes the rectangle around each side. The slanted ends of a gable only have edges near its corners.
- Boxes that are pushed into each other make no corner, since their triangles do not meet. Models that bend, and those with
  a second set of coordinates, have no edges.
- `foot` counts from the lowest point of the model, before the thing is made larger. In a file whose parts
  are turned differently it counts from where the thing has its zero.

## Things that are not alike

The node `chance` gives three numbers that are others for each thing. They come from the number of the entity in the level, so
a thing keeps its look when it moves, in saved games and for everybody who plays together. All pieces of a laid road or a fence count as one
thing. Mixed into a colour with `hue` and `multiply`, twenty crates of one model are twenty crates. `other` of a `surface` takes
other pieces of its pictures for each number and leaves the joints where they are, so that walls beside each other still
meet. What is not a thing, such as the far pictures of a large world, gets 0.5 for all three.

## Nodes

An input that takes any kind of value makes one of what comes in: a single number becomes as wide as the other values. A
colour that goes into a number is its red.

### Values

| Node | | What it gives |
|---|---|---|
| `number` | Number | One number |
| `color` | Color | A color |
| `vector` | Direction or Place | Three numbers |
| `parameter` | Parameter | What others can change: instances, levels, scripts and cutscenes |
| `time` | Time | Seconds since the game began, and waves between 0 and 1 |

### Surface

| Node | | What it gives |
|---|---|---|
| `coordinates` | Coordinates | Where on its pictures a point is: larger or smaller, turned, moved, and moving with time |
| `position` | Place | Where a point is: in the world, next to the thing it is on, or in its model |
| `thing` | Place of the Thing | Where the thing itself is. The same for all of its points |
| `edges` | Edges and Corners | How many metres it is to the next edge of a flat side, to the next corner that dirt gets stuck in, and up from the lowest point of the model |
| `chance` | Chance of the Thing | Three numbers from 0 to 1 that are others for each thing and stay with it, so that equal things differ |
| `normal` | Normal | The direction that the surface faces, in the world |
| `view` | View | The direction to the eye, and how far away it is |
| `vertex_color` | Vertex Color | What was painted onto the points of the model |
| `side` | Side | 1 on the front and 0 on the back |
| `fresnel` | Edge Light | More where the surface turns away from the eye |
| `own` | Model's Own Material | What the model's file says, to put something over it |

### Pictures

| Node | | What it gives |
|---|---|---|
| `picture` | Picture | What a picture has at some coordinates |
| `relief` | Relief | A normal from a normal map |
| `triplanar` | Picture from Three Sides | A picture that needs no coordinates, because it comes from the directions of the world |
| `triplanar_relief` | Relief from Three Sides | A normal from a normal map that needs no coordinates |
| `surface` | Surface from Pictures | Colour, relief, occlusion, roughness and height at once, from three sides and never the same twice |
| `flipbook` | Flipbook | One after the other of the small pictures that a large one is made of |

### Patterns

| Node | | What it gives |
|---|---|---|
| `noise` | Noise | Chance without steps, from 0 to 1: soft, billowing, or in cells |
| `checker` | Checkers | Squares that are 0 and 1 in turn |
| `lines` | Lines | Lines with smooth edges wherever the value is a whole number |

### Math

| Node | | What it gives |
|---|---|---|
| `add` | Add | A + B |
| `subtract` | Subtract | A - B |
| `multiply` | Multiply | A × B |
| `divide` | Divide | A / B, and 0 where B is 0 |
| `power` | Power | A to the power of B. Below zero A counts as zero |
| `least` | Smaller | The smaller of the two |
| `greatest` | Greater | The greater of the two |
| `rest` | Rest | What is left of A when B is taken away as often as it goes |
| `mix` | Mix | From A to B by a share |
| `clamp` | Clamp | Not below one value and not above another |
| `smoothstep` | Smooth Step | 0 below one value, 1 above another, and a soft way between them |
| `remap` | Remap | What goes from one value to another then goes from a third to a fourth |
| `choose` | Choose | One value where A is greater than B, and another one elsewhere |
| `invert` | 1 - | 1 minus the value |
| `saturate` | 0 to 1 | Not below 0 and not above 1 |
| `absolute` | Without Sign | The value without its sign |
| `negative` | Negative | The value with the other sign |
| `sine` | Sine | A wave from -1 to 1 for every 6.28 |
| `cosine` | Cosine | The same, a quarter ahead |
| `fraction` | Fraction | What comes after the point |
| `floor` | Round Down | The next whole number below |
| `round` | Round | The next whole number |
| `root` | Square Root | The square root. Below zero it is zero |
| `sign` | Sign | -1, 0 or 1 |
| `exponential` | Exponential | e to the power of the value |
| `dot` | Same Direction | 1 for two directions that are the same, 0 at a right angle, -1 for opposite ones |
| `cross` | Across | The direction that is at a right angle to both |
| `normalize` | Length of 1 | The same direction with a length of 1 |
| `distance` | Distance | How far two places are apart |
| `split` | Split | Each number by itself |
| `join` | Join | Several numbers as one value |
| `code` | Own Code | Lines of WGSL that end with `return`. They know their inputs by name, and `at` |

### Layers

| Node | | What it gives |
|---|---|---|
| `height_blend` | Blend by Height | B comes first where it is high and A is low, as sand fills the gaps between stones |
| `on_top` | On Top | Where a surface faces some way in the world, such as up for snow or dust |
| `add_relief` | Add Reliefs | Two normals of the same surface as one |
| `bump` | Relief from Height | A normal from how high a pattern is, in metres |
| `hue` | Hue | Turns a color around the wheel of colors and keeps how bright it is. 1 is all the way around |
| `saturation` | Saturation | How colorful a color is: 0 is gray and 1 as it was |

### Own code

`takes` names the inputs with their kinds, such as `height number, tint color`, and `gives` is `number`, `two`, `vector` or
`color`. The code is the inside of a WGSL function and ends with `return`. It knows its inputs and `at`:

| | |
|---|---|
| `at.uv`, `at.uv2` | Both sets of coordinates |
| `at.color` | What was painted on the points of the model |
| `at.world`, `at.local`, `at.origin` | The place in the world, in the model as it is posed, and where the part of the model has its zero |
| `at.normal`, `at.tangent`, `at.view`, `at.away` | The normal, the tangent with its side, the direction to the eye, and the metres to it |
| `at.seconds`, `at.front` | The time, and 1 on the front |

It cannot read pictures itself. They come in as inputs. A mistake is shown at its node.

## What happens to it

`compile` writes only what an output needs, so nodes that lead nowhere cost nothing. The crate `gpu` puts the text into the
shaders of models before any light falls on the surface. So light, shadows, decals, fog, poses and copies work as with any
other material. The offset moves depth and shadows too. Shaders are made on up to four other threads. Until they are there a thing
keeps the look that it had. What that takes and what surfaces cost is in the [README of `gpu`](../../gpu/README.md#materials-of-nodes).

Bounced light needs only one colour and one glow for all of a surface. `Compiled::average` works the nodes out for 32 places
without the graphics card, with other coordinates, directions and times each. A noise is chance there, a picture is its own
average, and own code gives the average of its inputs. It follows the parameters of each thing. What is more than half gone
or `blended` neither blocks that light nor passes it on.

With `live` every number in a node can change without another shader, which is what editors use.

## The panel in Studio

Materials open in a panel beside the level. **Create → Material…** makes one, and **Edit Material** opens that of the
selected object. The nodes are in the middle, what is chosen has its properties on the right, and a ball, a cube, a plane
or a model of the project wears the material on the left.

| | |
|---|---|
| A, or a double click on nothing | A list of all nodes, in which typing finds them |
| Drag from an output or an input | Connects. On nothing it opens the list with what fits, and connects that |
| Drag from an input that has a wire | Takes the wire off, to put it somewhere else |
| L, or a double click on a node | The preview shows only what this node gives, then its next output, then everything again |
| P | Makes a parameter out of a number, a color or a direction |
| C | A note around what is chosen. Whoever drags a note takes along what is in it |
| Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+D, Delete | Nodes with the wires between them, also from one material to another |
| F | Everything in view |

Everything can be done with the keyboard alone: *Connected With* in the properties lists what each input can come from.
Numbers change without another shader, so the preview, the level and a running game follow while somebody drags one.
**Start From** has the ready-made materials, and **Make an Instance of This** a file that only has other values.

## Limits

- At most 12 pictures and 32 rows of four numbers for parameters.
- An offset does not turn the normals. A `bump` or the normal of a wave has to say that, as in `water.bsmat`.
- "Place of the Thing" is the origin of the part of a model that it is on.
- On something with a skeleton, `position` in the model is the place after the pose.
- Blades of grass cannot wear one. On plants it can not be one that blends, and their flat pictures far away show its colours and holes alone. The ground only wears [surfaces](#on-the-ground), and in the far pictures of a large world things have their own materials.
- There is no refraction, clear coat, cloth or light through leaves in nodes. A model's own material can have these.
- Nodes cannot be collected into a node of one's own.

## Ready-made materials

`READY_MADE` has `rusty_metal`, `wet_stone`, `pulsing_lines`, `water`, `dissolve`, `snowed_on`, `hologram` and `lava`, which
need no picture, and twelve surfaces to build with: `stones`, `paving`, `concrete`, `plaster`, `bricks`, `planks`, `bark`, `soil`,
`moss`, `metal`, `roof` and `gravel`. **Start From** puts their pictures, sounds and dust beside the new file.

Everything in them is made by scripts in [ready/](../ready): [make_pictures.py](../ready/make_pictures.py) draws the pictures,
1024 by 1024 texels for one to 2.4 metres, [make_sounds.py](../ready/make_sounds.py) makes the sounds and
[make_materials.py](../ready/make_materials.py) writes the files. They all have the same parameters:

| Parameter | Meaning |
|---|---|
| `tint` | What the colour is multiplied with. For `metal` the colour of the paint |
| `scale` | How much larger everything on it is |
| `relief` | How deep it looks |
| `dirt`, `dirt_color` | Dirt in hollows and in patches, and most in corners and where the model is painted less **red** |
| `wear` | Lighter edges, where flat sides end and where the model is painted less **green** |
| `moves` | 1 for things that move |
| `turn` | 1 for a quarter turn: boards that stand. Only for those with pieces |
| `foot` | So many metres of dirt above the lowest point of the model, for what stands |
| `edge` | So many metres of worn edge around flat sides. Not 0 only for `planks`, `metal` and `concrete` |
| `along` | 1 for pieces that turn with a road |

Things made of `planks`, `bricks`, `concrete` and `metal` are not all alike, and have parameters for that:

| Parameter | Meaning |
|---|---|
| `each_hue` | How far the hue of one thing can be from the usual one. 1 is all the way around |
| `each_light`, `each_rough` | How much brighter or darker, and rougher or smoother |
| `each_place` | 1 for other pieces of the pictures on each thing, 0 for the same |

With all of them at 0 they look the same.

A material does not know what stands beside it. Where things meet, and where something round sticks out, is painted on the points
of the model: white is neither, red 0 is a corner full of dirt, and green 0 an edge that everybody touches. For levels that are written by a script,
[building.py](../ready/building.py) makes boxes with round, worn edges that are painted like this, and copies materials with their
files into a project. The examples [key_and_door](../../game-script/examples/key_and_door/make_models.py) and
[night_watch](../../../domains/game/game-runtime/examples/night_watch/make_yard.py) are built with it.
