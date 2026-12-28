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
  bounce 1
  mirrors 1
  sun -0.4 -1 -0.3 color 1 0.96 0.9 intensity 3 shadows
  fog 0.5 0.5 0.6 density 0.02 start 10
  mist 0.02 height 4
  look natural adapt 0.4 even 0.1 0.15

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
| `world` | `size`, `gravity`, `wind`, `sky-top`, `sky-horizon`, `sky-ambient`, `sky-texture`, `sky-air`, `bounce`, `mirrors`, `sun`, `fog`, `mist`, `look`, `finish`, `parts`, `layer`, `remember`, `navigation`, `nav-area`, `property` |
| `terrain` | `size`, `height-scale`, `surface`, `file`, `stamp`, `heights`, `row`, `layer`, `plant`, `mix`, `mix-row` |
| `asset NAME KIND "path"` | `sha256`, `bytes`. Kinds: `model`, `texture`, `sound`, `sound-bank`, `script`, `animation`, `effect`, `decal`, `material`, `mind`, `sequence`, `screen`, `color-table`, `font`, `ground`, `data` |
| `prefab NAME` | `node ID "name"` blocks. One node has no parent and is the root |
| `node`, `entity` | `parent`, `position`, `rotation` (quaternion x y z w) or `rotation-degrees`, `scale`, and the components below. `parent-joint "NAME"` puts a child [on a joint](#on-a-joint) |
| `entity` | also `always` and `layer NAME`, see [Parts and layers](#parts-and-layers) |
| `entity` that is a copy | `copy-of PREFAB`, then `override NODE ...` with any component line, a placement, `param`, or `without COMPONENT` |

A child is placed in its parent's space, and the scales are multiplied along the child's own axes. Under a parent that is both turned
and stretched unevenly this leaves out the skew that an exact product would have.

## Components

What is in `[ ]` can be left out. **The words of a line come in the order given here**: `offset 0 1 0 friction 1`
is refused at `friction`, because `friction` comes before `offset`, and the message gives the order of that line. That
holds for every line of the format.

```components
model ASSET [animation "CLIP" | graph ASSET] [material MATERIAL [on "PART"]] ...
collider SHAPE BODY [friction F] [bounce B] [offset X Y Z]
falling [drag D] [spin-drag D] [gravity G] [center X Y Z] [hold AXES] [hold-turn AXES]
breakable PATTERN [again N] [strength S] [density D] [bears PASCALS] [held HOW] [seed N] [inside TEXTURE] [color R G B] [dust EFFECT] [sound SOUND]
light directional [color R G B] [intensity I] [shadows]
light point RANGE [color R G B] [intensity I] [size METRES] [shadows]
light spot RANGE INNER OUTER [color R G B] [intensity I] [size METRES] [shadows]
effect ASSET [amount A] [size S] [speed S] [tint R G B OPACITY]
decal ASSET [size S] [picture N] [tint R G B OPACITY]
sound ASSET [event "NAME"] [volume V] [pitch P] [range METRES] [loop] [autoplay]
reverb sphere RADIUS [decay SECONDS] [damping D] [wet W] [send S] [fade METRES] [priority N]
reverb box X Y Z [decay SECONDS] [damping D] [wet W] [send S] [fade METRES] [priority N]
finish sphere RADIUS [fade METRES] [priority N] [exposure E] [warmth W] ...
finish box X Y Z [fade METRES] [priority N] [exposure E] [warmth W] ...
camera [fov DEGREES] [near METRES] [far METRES] [focus METRES] [stop F] [blades N] [active]
walker speed S [acceleration A] [priority N] [size NAME]
nav-link end X Y Z [one-way] [area NAME] [cost N]
nav-volume box X Y Z (area NAME | blocked)
joint KIND ...
vehicle [force N] [top S] [brake N] [steer DEGREES] [grip G] [drag D] [down D] [stabilizer S] [lock L] [roll R] [gears N]
wheel [radius R] [travel METRES] [hertz H] [damping D] [steered] [driven] [braked]
ragdoll [mass KILOGRAMS] [limp]
grip "JOINT" at X Y Z [degrees X Y Z]
path [closed] [width METRES]
rides ENTITY speed S [start METRES] [again | back] [near TAG] [turned | facing]
water sea [deep METRES] [flow X Z] [waves H L] [to DEGREES] [color R G B] [clear METRES] [foam F]
water lake X Z [deep METRES] [flow X Z] [waves H L] [to DEGREES] [color R G B] [clear METRES] [foam F]
water river [bed METRES] [deep METRES] [flow SPEED] [waves H L] [to DEGREES] [color R G B] [clear METRES] [foam F]
sequence ASSET [speed S] [start]
spawn GROUP
mind ASSET
senses [sight METRES] [angle DEGREES] [near METRES] [notice SECONDS] [hearing H] [remember SECONDS] of TAG ...
script ASSET
hidden
tags TAG ...
property NAME TYPE VALUE
```

| Line | What to know |
|---|---|
| `model` | `animation` plays a clip of the model over and over, `graph` an animation graph. `material` puts a [material of nodes](../../../platform/materials/docs/MATERIALS.md) on all of the model, and with `on` in place of the material of that name in the model's file. There can be several, one for each name |
| `collider` | SHAPE is `box X Y Z` (whole sides), `sphere RADIUS`, `capsule RADIUS HEIGHT` (with both round ends) or `mesh MODEL`. BODY is `static`, `dynamic KILOGRAMS`, `kinematic`, `character KILOGRAMS` or `sensor`. `friction` is 0.5 and `bounce` 0 without the word. A `character` has to be a capsule. It stays upright, and its game moves it |
| `falling` | How something `dynamic` moves, where it differs. `drag` and `spin-drag` slow it down, in parts of its speed per second. `gravity` is 1 without the word, 0 floats and less rises. `center` is where its weight is, next to its middle: low makes it hard to tip over. `hold` and `hold-turn` with some of `x y z` keep it from moving along or turning about these axes of the world |
| `breakable` | See [Breaking](#breaking) |
| `light` | Shines along -Z. Angles are from the middle to the side: full within INNER, nothing beyond OUTER. The colour is linear and 1 1 1 without the word, `intensity` 1. `size` is how wide what glows is, 0.1 without the word: a small lamp throws sharp shadows, a wide one soft ones, and shows wider in what shines |
| `effect` | Particles from the start. All numbers are factors, 1 without the word |
| `decal` | A mark on everything below: it points along -Y, and the top of its picture along -Z. `size` and `tint` are factors, 1 without the word. `picture` is which one of a file with several, counted from 0 |
| `sound` | A sound, an event of a bank, or a bank with `event`. Without `range` it is as loud everywhere. It waits for a script unless it says `autoplay` |
| `reverb` | How a room sounds around whoever is in it. 2 seconds, `damping` 0.35, `wet` 0.35, `send` 0.5, `fade` 2 metres, `priority` 0 |
| `finish` | How pictures are finished that are taken from within, in place of what the level says. The words are [those of the world](#lines) without `colors`, in the same order. What is not said is as usual, and not as in the level. `fade` is 2 metres outside of it and `priority` 0. Of two that overlap, the one with the higher priority comes on top. What a script says with `world.picture` counts everywhere |
| `camera` | Looks along -Z. `fov` is upright, 60 degrees; `near` 0.1 and `far` 1000. With `focus` things are sharp at that distance and blurred before and behind it as by the lens of a camera for full frame film: `stop`, 2.8 if nothing is said, says how wide it is open, from 0.7 for very much blur to 64 for none, and `blades` how many edges spots of light then have, which are round without it. The level starts with the `active` one, or else the first |
| `walker`, `nav-link`, `nav-volume` | See [Navigation](#navigation) |
| `joint`, `vehicle`, `wheel`, `ragdoll` | See [Joints](#joints), [Vehicles](#vehicles) and [Ragdolls](#ragdolls) |
| `mind` | A tree of what a character does and when, from a [`.bsmind` file](../../../platform/minds/docs/MINDS.md) |
| `senses` | Whom it sees and hears: those with one of the tags. Sees 20 metres far and 120 degrees wide, and within `near` 1.5 all around. Notices somebody at the end of its sight after 0.4 seconds. `hearing` is times how far noises carry, and `remember` how long it keeps somebody in mind, 8 seconds. With `sight 0` it is blind and with `hearing 0` deaf |
| `grip` | Where a hand goes while something is carried, one line for each. See [On a joint](#on-a-joint) |
| `path`, `rides` | See [Paths](#paths). `point`, `road` and `along` lines after `path` say where it goes and what is on it |
| `water` | See [Water](#water) |
| `sequence` | See [Cutscenes](#cutscenes). `role "NAME" ENTITY` lines after it say who plays |
| `script` | `param NAME TYPE VALUE` lines after it set its parameters |
| `hidden` | It is not seen from the start, with all that hangs on it: models, lights, effects, marks and water. It still collides, and its scripts go on. A script shows it with `entity.visible = true`, and a cutscene with its `visible`. The editor always shows it, so that it can be placed |
| `tags` | For `world.find_all` |

The lines of `world` that have several words:

```world
sky-air DUST [density AIR] [clouds SHARE] [clouds-from METRES] [clouds-high METRES] [ice SHARE] [above METRES] [stars STRENGTH] [land R G B] [moon DAY] [moonlight STRENGTH] [moon-from X Y Z] [moon-color R G B] [moon-size DEGREES] [moon-full]
sun X Y Z [color R G B] [intensity I] [shadows]
fog R G B [density D] [start METRES]
mist DENSITY [height METRES] [floor Y] [forward SHARE] [color R G B]
look CURVE [adapt SHARE] [stops DOWN UP] [even DARK BRIGHT]
finish [colors ASSET] [exposure E] [saturation S] [contrast C] [bloom B] [vignette V] [warmth W] [tint T] [table SHARE] [grain G] [fringe F] [shutter S] [dark R G B] [middle R G B] [bright R G B]
parts CELL [reach METRES] [far METRES] [memory MIB]
layer NAME [off]
navigation [NAME] radius R height H climb C slope DEGREES [cell S]
nav-area NAME cost N
property NAME TYPE VALUE
```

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
- The radius is measured from walls and edges as they really are: it is not rounded up to whole
  cells. A walker never gets through a straight opening narrower than twice its radius, and always
  through one that is twice its radius and two cells wide. The surface is drawn with straight edges,
  which at a corner can come up to a cell and a half closer than the radius.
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

## Joints

A `joint` holds two things together. Things stand in the level the way the joint has them at rest: that is
where its angles and ways are zero.

```text
joint hinge at -0.5 0 0 axis 0 1 0 limits -110 0 spring 0 1 1 break 2000
joint slider axis 0 1 0 limits 0 4 motor 1.5 20000
joint rope to 12 at 0 0.5 0 end 0 3 0
```

`joint KIND [of ENTITY] [to ENTITY] [at X Y Z] ... [break NEWTONS] [break-torque NEWTON-METRES] [touch]`

| Kind | Leaves open | Own words |
|---|---|---|
| `fixed` | nothing | |
| `ball` | turning | `[axis X Y Z swing DEGREES twist FROM TO]` limits how far the axis leans and turns |
| `hinge` | turning about an axis | `axis X Y Z [limits FROM TO]` and a drive |
| `slider` | moving along an axis | the same, in metres |
| `rope` | everything within a length | `end X Y Z [length METRES]` |
| `spring` | everything, but it pulls and pushes | `end X Y Z [length METRES] hertz H damping D` |

- It holds the entity it belongs to, or the one that it is `of`. An entity with nothing but a joint `of`
  another is how something gets a second joint.
- It holds it to the world, or `to` another entity. At least one of the two has to be `dynamic`.
- `at`, `axis` and `end` are in the space of the entity that the joint belongs to. `end` is on the other
  thing. A length that is not there is the one in the level.
- A drive is `motor SPEED FORCE`, in degrees per second and newton metres, or metres per second and newtons.
  Or it is `spring TARGET HERTZ DAMPING [force F]`, which goes to an angle or place and holds it. Speeds and
  angles are those of the held thing as seen from what it is fastened to, turning to the left when the axis
  points at you.
- `HERTZ` is how often it would swing in a second, whatever it weighs. With a `DAMPING` of 0 it swings for
  ever, with 1 it comes to rest without swinging. So the same numbers work for a cupboard and a castle gate.
- `break` and `break-torque` are what it bears. A joint that breaks is gone, and scripts hear about it.
- The two do not collide with each other, unless it says `touch`.

## Vehicles

```text
entity 8 "Car"
  collider box 1.8 0.6 4 dynamic 1200
  vehicle force 6000 top 40 brake 12000 steer 32 grip 1.2 drag 0.5

entity 9 "Front left"
  parent 8
  position -0.85 -0.4 -1.35
  model wheel
  wheel radius 0.35 travel 0.2 hertz 1.6 damping 0.5 steered braked
```

- `vehicle [force NEWTONS] [top M/S] [brake NEWTONS] [steer DEGREES] [grip FRICTION] [drag D] ...` drives on the
  wheels right below it. It faces -Z. The force pushes it from standing still and is gone at `top`. `drag` is
  the newtons of air at 1 m/s, and grows with the square of the speed. A vehicle has more of these:
  - `down D` presses it onto the road, in newtons at 1 m/s like `drag`. A racing car has some.
  - `stabilizer S` holds its axles level, in parts of the strength of its springs.
  - `lock L` from 0 to 1 is how firmly two driven wheels of an axle turn together. With 0 one of them spins on ice
    while the other stands on dry road, with 1 it cannot.
  - `roll R` from 0 to 1 is how far it leans in bends and dives as it brakes. 1 is what its height does by itself,
    which turns over a tall one.
  - `gears N` gives it an engine with up to 12 gears. The first one has the whole `force`, the last one ends at `top`.
    Without gears the force falls evenly.
- Tyres hold best while they slip a little and less once they slide, and share what they hold between turning,
  driving and braking. The `friction` of the ground counts too: 0.5 is a dry road, 0.05 is ice.
- `wheel [radius R] [travel METRES] [hertz H] [damping D] [steered] [driven] [braked]` belongs in the middle of
  the wheel, where it is while the vehicle stands, and can move up by `travel` from there. It has no collider
  and finds the ground by itself. `hertz`
  and `damping` are how the vehicle bounces on its springs: 1 to 2 for a car, more for a racing car.
- A script drives it with `entity:drive`. The engine moves and turns the wheels. Its model rolls, but what hangs
  on the wheel does not, such as the brakes.

Numbers that are not there are those of the example, `down 0`, `stabilizer 0.3`, `lock 0.5`, `roll 0.3` and
`gears 0`.

## Ragdolls

`ragdoll [mass KILOGRAMS] [limp]` is about how an entity falls that has a model with bones, or one on an
entity below it. Every such entity can fall when a script says `entity:go_limp()`, also without the
line. It is there for two things:

- `mass` is the weight of the whole body. Without it the weight is that of the collider, or goes by the
  size of the body.
- `limp` lets it lie there from the start: it falls when the level begins.

The limbs come from the model by themselves: a capsule or a box for each part of the body, as large as the
skin around it. Knees and elbows bend one way only. What is `breakable` cannot fall like this.

## On a joint

```text
entity 9 "Sword"
  parent 8
  parent-joint "hand.r"
  position 0 -0.1 0
  model sword
```

The child hangs on that joint of its parent's figure, or of a figure on an entity below the parent, and its
place is next to the joint. It moves with every pose, also when the figure falls. What is `dynamic` or a
`character` has no body until a script lets go of it with `entity:detach()`. Vehicles and wheels cannot hang like
this, and neither can the root of a prefab.

What people carry says itself where their hands go:

```text
prefab rifle
  node 1 "Rifle"
    model rifle
    collider box 0.1 0.2 0.9 dynamic 4
    grip "hand.r" at 0 -0.1 0
    grip "hand.l" at 0 -0.05 -0.4 degrees 0 0 90
```

`grip "JOINT" at X Y Z` is a place on this thing. As long as somebody carries it, by `parent-joint` or because a
script says `entity:attach_to`, that joint of their figure holds on there. With `degrees` the hand is also turned
like that next to the thing. Two things can both have a grip for the same hand: it holds what was taken last,
and goes back to the other one when that is gone. Joints that the figure does not have are left out. A grip that
the arm does not get at for half a second is said once in the log.

## Paths

```text
entity 20 "Country road"
  position 0 0 40
  path width 6
  point 0 0 0
  point 40 2 -10
  point 90 2 -60 width 8 roll 4
  road shape 6 wider 1 paint Gravel texture asphalt
  along model lamp every 25 side 4.5 turn 90 upright

entity 21 "Bus"
  rides 20 speed 8 back turned
```

A path is a smooth line through the points of its entity, in the space of that. It needs two points, or
three if it is `closed` and leads back to the first. `width` is 4 metres without the word. The lines
after it:

```path
point X Y Z [width W] [roll DEGREES]
point X Y Z corner [width W] [roll DEGREES]
point X Y Z in X Y Z out X Y Z [width W] [roll DEGREES]
road follow [wider M] [paint LAYER] [texture TEXTURE] [normal TEXTURE] [material MATERIAL] [tile ACROSS ALONG] [color R G B] [roughness R] [thick T] [friction F]
road shape FADE [wider M] [paint LAYER] [texture TEXTURE] [normal TEXTURE] [material MATERIAL] [tile ACROSS ALONG] [color R G B] [roughness R] [thick T] [friction F]
road free [texture TEXTURE] [normal TEXTURE] [material MATERIAL] [tile ACROSS ALONG] [color R G B] [roughness R] [thick T] [friction F]
road shape FADE [wider M] [paint LAYER] bare
along (model ASSET | copy-of PREFAB) every METRES [gaps A B] [side M] [up M] [turn DEGREES] [size S] [fit] [ground] [upright] [bend] [not-solid]
along model ASSET [material MATERIAL] every METRES [gaps A B] [side M] [up M] [turn DEGREES] [size S] [fit] [ground] [upright] bend solid-box
```

| Line | What to know |
|---|---|
| `point` | The path goes through it smoothly. At a `corner` it goes straight to the point and straight on. With `in` and `out` it is a cubic Bézier curve, and these are the handles before and after the point, counted from the point. `width` and `roll` go over evenly from point to point. A positive `roll` leans to the right |
| `road` | One for each path. `follow` lies on the ground, wherever that is, and the heights of the points do not matter. `shape` brings the ground to the height of the path, and back to its own within FADE metres beside it. `free` leaves the ground alone, such as on a bridge, and has an underside |
| `wider`, `paint` | So many metres on each side belong to the road for the ground. `paint` covers the ground below with one of its layers. A `bare` road is only that: a path trodden in the ground, or a flat strip to build on |
| `tile` | Metres of the picture across and along, 0 4 without the word. 0 across is the whole width. The upper side of the picture points along the path |
| `material` | A material for the road, or for the models along the path. It takes the place of the pictures, the colour and the roughness, also of what the models have of their own, and says what they are like to touch. It is laid in the world, so its pieces fit. On a road, stones and boards turn with its bends if the material has a parameter `along`, as the ready ones do. On models along the path they do not |
| `thick` | How far the sides go down, 0.2 metres without the word. `roughness` is 0.9, `friction` 0.5 |
| `along` | The same thing over and over, up to 16 lines for each path. -Z points along the path, and `turn` turns that. `side` is to the right, `gaps` keep the beginning and the end free. `fit` changes the distance a little, so that the last one is at the end of the path |
| `ground`, `upright` | Stands on the ground instead of the path, and does not lean on slopes |
| `bend` | The model is bent like the path, for fences, rails and walls. All of its length along Z becomes one step of `every` metres |
| `not-solid` | Nothing collides with a `model`. The colliders of a prefab are its own matter |
| `solid-box` | What bends collides as its bent box. A long wall of many triangles takes much less memory with it |

The file only has the path. A game makes the rest when it loads the level: the ground is another one then, and
roads and the things along them are entities like any other, with the `layer` and `always` of the path's
entity and a property `path` that names it. So walkers, colliders, `parts` and other players know them. A path
in a prefab has its road and row in every copy that a script spawns, too. Nothing of such a copy lies on the
ground or shapes it: all of it is where the path is, as with `free`.

A `free` road and what stands along it, without `ground`, go with the entity of the path when that moves.
What lies on the ground stays, and so does everything in a world that is loaded in `parts`. A script that
moves such a path gets an error that says so, and there is a warning in the log if something else has moved it.

`rides ENTITY` moves something along the path of another entity from the beginning of the game, at `speed`
metres per second. Below zero it goes backwards. It starts `start` metres from the beginning of the path and stops at the
end. With `again` it begins anew, with `back` it turns around. On a closed path it goes round and round. `turned`
keeps -Z along the path. It carries who stands on it if it has a `kinematic` collider. A `character` walks
along the path on its feet.

With `near TAG` it goes to the place on the path next to the nearest thing with this tag, at `speed` at most.
`facing` keeps -Z towards that. So a camera on a rail is

```text
entity 30 "Camera"
  camera fov 50 active
  rides 20 speed 12 near player facing
```

Scripts know `entity:path_at(metres)`, `entity:path_nearest(point)`, `entity:path_length()` and `entity:ride(path)`.

In the level editor, Create > Path and Create > Road put a point with each click on the ground. A click on
the first point closes the path, Escape ends it, and Draw Path (L) goes on with the selected one. Its points,
the marks between them for new ones and the handles beside them can be pulled in the view. Everything else is in the inspector.

## Water

```text
entity 40 "Sea"
  position 0 -2 0
  water sea waves 1.2 30 to 60

entity 41 "Mill pond"
  position 80 6 -40
  rotation-degrees 0 20 0
  water lake 40 25 deep 5 clear 3

entity 42 "Brook"
  path width 7
  point -60 9 0
  point 0 7 -12
  point 58 6.1 -40 width 12
  water river bed 6 deep 1.5 flow 1.6 waves 0.08 2.5
```

The surface is as high as the entity. `sea` is wherever the ground is lower. `lake X Z` has these sides, across
and along its entity, and turns with it. Its corners are meant to be hidden in the ground around it. A `river`
goes along the path of its entity and is as wide as that. With `bed` the ground is dug out below it, `deep`
metres in the middle and less towards the sides, and goes back to its own height within so many metres beside
it. Without `bed` the river lies on whatever is there.

- `deep` is how far down there is water: 1000 metres in the sea, 20 in a lake and 2 in a river without the word.
  What is below that is dry, such as a tunnel.
- `flow` takes along what floats: metres per second to the right of the entity and backwards. A river has one
  number, along its path. At its sides it is slower.
- `waves H L` are at most `H` metres from the lowest to the highest place, and the longest are `L` metres long. They
  go to -Z, or so many degrees to the left of it with `to`. Waves higher than 0.14 of their length would break and
  are refused. How fast they go follows from their length, as on deep water.
- `color` is that of deep water, linear and 0.01 0.045 0.05 without the word. `clear` is after how many metres most of
  what is behind the water has that colour, usually 6. `foam` along shores goes from 0 to 1 and is 0.5.

What is `dynamic` floats by the part of its volume that is under water: light things rise and heavy ones sink, and
they lie on the waves that are drawn. What is heavier than 1000 kilograms for each cubic metre sinks. A `mesh` counts
as filled. A `character` swims where it does not get down to the ground any more. Walkers go around water that is
deeper than a metre. All water is loaded from the start, also in a level in parts. Where two overlap, the higher
surface counts. Water can move, except for a river with a `bed`.

Scripts get the events `water_enter` and `water_exit`, and know `water.at(point)`, `entity.swimming` and
`entity.submerged`.

## Cutscenes

```text
entity 12 "Arrival"
  position 40 0 -8
  sequence arrival start
  role "Guard" 7
  role "Gate" 9
```

`sequence ASSET [speed S] [start]` gives an entity a cutscene, an asset of the kind `sequence` (`.bsseq`).
Places in it are relative to this entity, so the same scene can happen anywhere. `role "NAME" ENTITY` lines
say who plays the roles of the file. Those that the file brings itself need no line. With `start` it plays from
the moment the entity is there, without it a script has to say `entity:play_sequence()`. On a copy of a
prefab, `override NODE sequence ...` and `override NODE role ...` set it as a whole. What such a file can hold is
described in [SEQUENCES.md](../../../platform/sequence/docs/SEQUENCES.md).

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

`sky-air DUST` works the sky out from where the sun stands: blue by day, red in the evening, dark once it
has set. The `color` and `intensity` of the sun are then what it sends to the top of the air. What gets through
to the level is less and redder the lower it stands, and clouds, shade and what is far away follow as well. A
clear day has a `DUST` of 1, and at 10 it is hazy, with a white glow around the sun. `density` is how much air
there is, 1 as on Earth, `above` how high the level is over the sea, `stars` how bright they are at
night, 1 as they look to eyes that are used to the dark, and `land` the colour of the land around it.
`clouds` is the share of the sky behind clouds, 0.25 if nothing is said. They begin at a height of `clouds-from`
metres in the level, 1200 if nothing is said, and the highest are `clouds-high` metres high, 1400 if nothing is said.
They go with the `wind`, and their shade goes over the land. At the quality `low` they are flat.
`ice` is how much of the sky has thin clouds of ice, far above the others: single threads at 0.2, many at 0.5, and a
veil over all of it at 1. There is none if nothing is said. They shade nothing, and `clouds 0` leaves them alone. With a sun that is no line in `world` but a
`light directional` of an entity, a script that turns the entity makes days and nights.
[How it works and what it costs](../../../platform/gpu/README.md#computed-sky).

Such a sky has a moon as well, without any words for it. It is a full one, so it stands across from the sun: it is
not there by day, comes up while the sun sets, and lights the night. The rest is for those who want another one.

- `moon DAY` is the day of the month, from 0 to 29.5. The moon is new at 0 and beside the sun, half at 7.4, when it
  stands high at sunset, full at 14.8, and half again at 22.1, when it comes up at midnight. How much of it shines,
  how much light it gives and where it stands all follow from that and from the sun. North is towards −Z and the sun
  sets towards −X, so where a level has its evening sun elsewhere only a new and a full moon stand right without
  `moon-from`.
- `moonlight STRENGTH` is how strong its light is, 1 as it looks to eyes that are used to the dark. With 0 there is no
  moon, and nights only have their stars.
- `moon-from X Y Z` is the way to it, for a place of its own. The sun still says how much of it shines, unless it has
  the word `moon-full`.
- `moon-color R G B` is the colour of its light, and `moon-size DEGREES` how wide it is, 0.53 as the real one if nothing
  is said and up to 20.

`bounce AMOUNT` from 0 to 1 lets surfaces pass light on to each other: 1 is as much as they do in the
world, and without the line they pass on none. A room then gets light only through its windows and
from its lamps, a red wall colours the floor next to it, and what glows lights what is around it.
Nothing is prepared, so all of it follows when lamps, doors and the sun move. The quality `low`
leaves it out. [How it works and what it costs](../../../platform/gpu/README.md#light-that-bounces).

`mirrors AMOUNT` from 0 to 1 shows what stands around in smooth surfaces, such as polished metal, wet
floors and glass. They find it in the picture, so what is outside of that or hidden in it is not in the
mirror, and there they show the light around or the sky, as they do everywhere without the line.
Surfaces with a roughness above 0.4 are too dull for it. The qualities `low` and `medium` leave it out.
[How it works and what it costs](../../../platform/gpu/README.md#mirrors).

`mist DENSITY` fills the air with fine drops or dust, so that light can be seen on its way: beams of
spots and of the sun through windows, with the shadows in them, and a glow around lamps. The density is
the share of light that a metre takes, 0.01 for a damp night and 0.05 for a smoky room. With `height`
a third of it is left that far above the `floor`, so it lies on the ground. `forward` says how much of the
light goes on the way it came, from 0 for dust to 0.8 for drops: then lamps that shine towards the eye
have a strong glow. `color` below 1 makes dark smoke. It is there up to 128 metres from the eye, and `fog`
hides what is further. [How it works and what it costs](../../../platform/gpu/README.md#light-in-the-air).

`look CURVE` says how light becomes colours on the screen. `natural` is for lamps, fire and sun: what is
bright keeps most of its colour on the way to white, and shadows are deep, as on film. `neutral`, as
without the line, shows things in plain light in exactly their colours, and `film` is soft and pale.
`exposure` makes everything brighter by so many stops: 1 is twice as bright, -1 half as bright, and nothing
else changes it. `white` is the temperature in kelvin of light that looks white, as on a camera: 6500 is
daylight and leaves everything as it is, and at 3000 a street in the light of its lamps is no longer orange, and
what the moon or the sky lights is blue. With
`adapt` the exposure follows the picture, as eyes get used to the dark: the share says how far, so at 0.6
a night is still darker than a day, and `stops` how far down and up it may go, -3 and 2 if nothing is
said. `exposure` then comes on top. `even` brings dark and bright parts of one picture that share of the way towards the middle, so
that shadows show what is in them and bright windows what is behind them. [How it works and what it costs](../../../platform/gpu/README.md#exposure).

`finish` says what is done to the whole picture at the end. A script changes the same with `world.picture`,
for a while or for good. That comes on top of the exposure and the white of `look`. All are as here if nothing is said:

| Word | Says |
|---|---|
| `exposure` 1, `saturation` 1, `contrast` 1 | What light, the strength of colours and the way from dark to bright are multiplied by |
| `bloom` 0.05 | How much of bright light spills over what is beside it, up to 1 |
| `vignette` 0 | How much darker corners are, up to 1 |
| `warmth` 0, `tint` 0 | From -1 for cold and green light to 1 for warm and pink |
| `dark`, `middle`, `bright` 1 1 1 | The colours that dark parts, those in the middle and bright ones are multiplied by, up to 8 |
| `colors` | A `color-table` from a program for colours, a `.cube` file for pictures as a screen shows them (sRGB). It has a new colour for each |
| `table` 1 | How far colours go to those in the table |
| `grain` 0 | Grain as on film, up to 1 |
| `fringe` 0 | How far red and blue come apart towards the corners, up to 1 |
| `shutter` 0 | For what share of the time between two pictures the shutter is open. What moves in it is blurred: 0.5 looks like most films. Only with `temporal` smoothing |

## Ground

Heights are a grid of points over the whole terrain, `row` by row along z, each from low to high x.
Up to 8 `layer NAME [tile METRES] [color R G B] [roughness R] [texture ASSET] [normal ASSET] [material ASSET]` lines
say what the ground is made of. `mix COLUMNS ROWS` is a second grid, which may be finer or coarser
than the heights. Its `mix-row` lines hold two hexadecimal digits for every layer at every point, in
the order of the `layer` lines. They add up to 255. Without `mix` the first layer covers everything,
and without layers the game chooses a look by `surface`.

`material` is a [material of nodes](../../../platform/materials/docs/MATERIALS.md#on-the-ground) with a node
`surface`. The layer has its pictures, their size and its roughness, and does not repeat. `color` is multiplied
with it, and where two such layers mix, the higher parts of one stand out of the other, as stones out of
sand. Its grip, sounds and dust count where the layer has none.

A `layer` line can go on with what the ground is like to touch:
`[friction F] [bounce B] [grip G] [step SOUND] [hit SOUND] [dust EFFECT]`. `friction` is 0.5 and
`bounce` 0 unless given, as for a `collider`. `grip` is how well tyres hold, 1 as on a dry road, and
goes by the friction without it, so 0.5 gives 1. Where layers mix, these three mix as they do.
`step` and `hit` name sounds or events of a sound bank and `dust` an effect. The game itself plays none
of them: a script finds them where something steps or hits
([Ground](../../../platform/game-script/README.md#ground)).

Ground with more than 1,025 points along a side is in a file of its own. `file ASSET` names it, an
asset of the kind `ground` (`.land`), and takes the place of `stamp`, `heights` and `mix`. It holds
heights, the mix and holes in tiles of 128 by 128 cells, at several levels of detail, so that a game
only reads what is near. `size` stays the side in metres and `layer` lines stay here, as many as the
file has. The format is described in [`land.rs`](../src/land.rs): up to 32,768 cells along a side,
heights up to 16,000 m in steps of 1/512 m. The level editor reads and writes the heights of both kinds of ground as
pictures ([Heights as pictures](../../../domains/game/game-runtime/docs/STREAMING.md#heights-as-pictures)).

### Plants

A `plant` line lets one kind of thing grow on the ground: trees, bushes, flowers, stones, or grass, one blade at
a time. A level says where a kind likes to be and never names a single plant. Where they stand follows from
the line and the ground alone, so everybody who plays together has the same wood without a word about it.

```terrain
plant oak model oak on Turf every 11 size 0.8 1.35 slope 0 32 groups 60 0.35 sink 0.12 sway 1 reach 900 solid 0.36 4
plant grass on Turf every 0.1 size 0.12 0.42 color 0.2 0.3 0.07 varied 0.45 reach 60
```

The words come in this order, and all but the name may be left out:

| Word | Meaning | Without it: models | blades |
| --- | --- | --- | --- |
| `model ASSET` | what grows. Without it blades of grass do | | |
| `on LAYER` | the layer of the ground it grows on. Where the layer has half of the ground, half as many stand there | everywhere | everywhere |
| `every METRES` | how close two of them are at most, on average | 6 | 0.16 |
| `size LEAST MOST` | a factor for a model, and the height of a blade in metres | 0.8 1.25 | 0.15 0.4 |
| `slope LEAST MOST` | how steep the ground may be, in degrees | 0 40 | 0 40 |
| `heights LEAST MOST` | how high the ground may be, in metres | any | any |
| `groups METRES GAPS` | grows in groups about as wide, which leave this share of the ground empty | evenly | evenly |
| `leans SHARE` | 0 grows straight up, 1 square to the ground | 0 | 0 |
| `sink METRES` | how deep the foot is in the ground, for size 1 | 0 | 0 |
| `color R G B` | multiplied with a model's own, or the colour of the tips of blades | 1 1 1 | 0.22 0.34 0.09 |
| `varied SHARE` | how much darker some are than others | 0.15 | 0.3 |
| `sway AMOUNT` | how far the `wind` of the level moves it | 0 | 1 |
| `reach METRES` | how far away the last ones are drawn | 250 | 60 |
| `shadows` or `no-shadows` | | shadows | none |
| `solid RADIUS HEIGHT` | an upright capsule for size 1 that walkers, bodies and rays run into and paths lead around | nothing | nothing |
| `material ASSET on "NAME"` | a material of nodes in place of the one with this name in the file of the model, or without `on` of all that are not named. The words can come several times | its own | not for blades |

A level has at most 32 kinds. Two solid ones are at least 0.5 m apart, others 0.05 m, and `reach` is at most 1,000
times `every`. The foot of a model is its origin, and +Y is up. A model needs no simpler versions for the
distance: the game makes them. In its own file, a material whose light goes through
(`KHR_materials_diffuse_transmission`) makes leaves glow against the sun.

A plant can wear [materials of nodes](../../../platform/materials/docs/MATERIALS.md) as a thing does: frost on all of
it, or moss on its bark alone. All of a kind wear the same, so two kinds with the same model are two looks of it. The
flat pictures of the distance show the colours and the holes that the nodes make from pictures and coordinates. They
do not show glow, shine, time, and what depends on where a plant stands. Materials that blend cannot be on plants, which
then keep their own.

```terrain
plant pine model pine on Turf every 7 reach 900 material frost material moss on "Bark"
```

A `clear` line keeps plants away from a round place: where a house stands, along a path, at a camp. With `of` it is
for one kind only.

```terrain
clear 24 -8.5 radius 6
clear 40 12 radius 3 of oak
```

A level has at most 16,384 of these places, each with a radius of at most 500 m. What stood outside of one stays exactly
where it was. In the editor two brushes of the ground panel make them, *Clear Plants* and *Grow Plants*.

## Assets

Paths are relative to the project folder and use `/`. Refused, each with a message: absolute
paths, `..`, links that lead out of the folder, names Windows cannot store, two entries for one
file, files whose size or SHA-256 differs, and files that are too large (scripts, effects, decals, minds and screens 1 MiB,
animation graphs, sequences and sound banks 16 MiB, textures and sounds 256 MiB, models and data 1 GiB, 16 GiB per level). A model, animation
graph, effect, decal, mind, sequence or screen that points at other files needs those in the table too.

`Asset::from_file` measures a file for the table. `LevelDocument::verify_assets` checks all of
them. `LevelDocument::read_asset` checks the bytes it returns.

## Limits

Cells at least 8 m wide, a `reach` of at most 32 cells, 64 layers of entities, four navigation sizes
and 63 kinds of ground besides `ground`.

4,096 points and 16 `along` lines for each path, and 65,535 things and pieces of road along it.

100,000 entities in the file, 400,000 after prefabs are unfolded and paths have put theirs in, 1,000 nodes per prefab, 64
parents above an entity, 64 MiB per file. A prefab cannot contain another prefab.
